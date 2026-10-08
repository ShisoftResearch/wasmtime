import csv
import hashlib
import io
import json
import re
import xml.etree.ElementTree as ElementTree
from collections import Counter
from pathlib import Path


ROOT = Path(__file__).resolve().parent
BACKENDS = ("norec", "tl2", "tl2cm", "lsa")
VARIANTS = tuple(
    f"{profile}-{mode}"
    for profile in ("default", "mvcc")
    for mode in ("development", "production")
)
INDEX_PATH = "src/test/org/deuce/benchmark/stmbench7/test/backend/IndexTest.java"
INDEX_EXPORTS = {
    "testPut": "indexPut",
    "testPutIfAbsent": "indexPutIfAbsent",
    "testGet": "indexGet",
    "testGetRange": "indexRange",
    "testRemove": "indexRemove",
    "testIterator": "indexIterator",
    "randomTest": "indexRandom",
}


def load_json(path):
    return json.loads(path.read_text())


def source_inventory():
    discovered = {}
    workloads = []
    java_files = sorted((ROOT / "upstream/src/test").rglob("*.java"))
    for path in java_files:
        relative = path.relative_to(ROOT / "upstream").as_posix()
        source = re.sub(r"/\*.*?\*/|//[^\n]*", "", path.read_text(), flags=re.S)
        methods = []
        if re.search(r"extends\s+TestCase\b", source):
            methods.extend(re.findall(r"public\s+void\s+(test\w+)\s*\(", source))
        methods.extend(re.findall(r"@Test\s+(?:public\s+)?void\s+(\w+)\s*\(", source))
        if methods:
            discovered[relative] = sorted(set(methods))
        if re.search(r"public\s+static\s+void\s+main\s*\(", source):
            workloads.append({
                "source": relative,
                "kind": "main_driver",
                "status": "not_run_as_full_workload",
                "reason": "Requires its own inputs, benchmark parameters, or execution model; not a JUnit method.",
            })
        elif "/stmbench7/correctness/" in relative:
            workloads.append({
                "source": relative,
                "kind": "correctness_helper",
                "status": "compiled_only",
                "reason": "Invoked by a benchmark driver; compilation is not an invariant or opacity-check execution.",
            })
    inventory = load_json(ROOT / "inventory.json")
    expected = {entry["path"]: sorted(entry["methods"]) for entry in inventory["junit"]}
    if discovered != expected or len(java_files) != inventory["java_files"]:
        raise ValueError("Source discovery differs from inventory; update the inventory before reporting.")
    return inventory, workloads


def baseline_result(entry, method, backend):
    classname = entry["path"].removeprefix("src/test/").removesuffix(".java").replace("/", ".")
    path = ROOT / "baseline" / backend / f"TEST-{classname}.xml"
    if not path.exists():
        raise ValueError(f"Missing Java baseline: {path}")
    suite = ElementTree.parse(path).getroot()
    evidence = path.relative_to(ROOT).as_posix()
    tests = [test for test in suite.findall("testcase") if test.get("name") == method]
    if len(tests) > 1:
        raise ValueError(f"Duplicate Java test result: {classname}#{method}")
    if not tests:
        if "Timeout occurred" not in ElementTree.tostring(suite, encoding="unicode"):
            raise ValueError(f"Unexplained missing Java test: {classname}#{method}")
        return {"status": "not_run_class_timeout", "evidence": evidence,
                "detail": "Class process exceeded its guard; Ant did not report this method's completion."}
    test = tests[0]
    errors = test.findall("error") + test.findall("failure")
    detail = "\n".join(ElementTree.tostring(error, encoding="unicode") for error in errors)
    status = "passed"
    if "Timeout occurred" in detail:
        status = "timeout"
    elif "AssertionError" in detail or "AssertionFailedError" in detail:
        status = "assertion_failure"
    elif errors:
        status = "error"
    elif test.find("skipped") is not None:
        status = "skipped"
    return {"status": status, "evidence": evidence, "detail": detail or None}


def results_matrix(group, names):
    matrix = {}
    for variant in VARIANTS:
        filename = f"results-{group + '-' if group else ''}{variant}.json"
        document = load_json(ROOT / filename)
        if set(result["export"] for result in document["results"]) != set(names):
            raise ValueError(f"Incomplete export set in {filename}")
        matrix[variant] = {}
        for name in names:
            outcomes = [result for result in document["results"] if result["export"] == name]
            expected = {(collector, attempt)
                        for collector in ("Copying", "DeferredReferenceCounting")
                        for attempt in range(1 if name == "indexRandom" else 3)}
            actual = {(result["collector"], result["attempt"]) for result in outcomes}
            if actual != expected or len(actual) != len(outcomes):
                raise ValueError(f"Incomplete collector/repetition matrix: {filename}#{name}")
            matrix[variant][name] = {
                "counts": dict(sorted(Counter(result["status"] for result in outcomes).items())),
                "evidence": filename,
                "outcomes": outcomes,
            }
    return matrix


def kotlin_result(exports, matrix):
    results = {variant: {name: matrix[variant][name] for name in exports} for variant in VARIANTS}
    counts = Counter()
    for variant in results.values():
        for record in variant.values():
            counts.update(record["counts"])
    failures = set(counts) - {"passed"}
    status = "passed" if not failures else next(iter(failures)) if len(failures) == 1 else "mixed_failure"
    return {"status": status, "counts": dict(sorted(counts.items())), "variants": results}


def disposition(entry):
    path = entry["path"]
    if "/agent/" in path or "/reflection/" in path or path.endswith("/AtomicBlockIDTest.java"):
        return "jvm_specific", "JVM agent, reflection, annotation, or field-offset contract, not a literal Wasm test."
    if path.endswith(("/IrrevocableTest.java", "/IrrevocableContextTest.java", "/UnsafewTest.java")):
        return "unsupported_contract", "Deuce irrevocable/unsafe execution has no specified equivalent in this Kotlin SDK."
    if path.endswith(("/ParallelAbortTest.java", "/parallel/StaticUpdate.java")):
        return "requires_concurrency", "Requires actual concurrent workers, shared transactional objects, and retry/abort policy; serial substitution would weaken the test."
    raise ValueError(f"Unclassified source method in {path}")


def concurrency_matrix():
    paths = [ROOT / f"results-concurrency-{variant}.json" for variant in VARIANTS]
    if not any(path.exists() for path in paths):
        return None
    matrix = {}
    expected_scenarios = {"sharedRootHandoff", "forcedReadWriteConflict", "parallelAbort", "staticUpdate"}
    expected_sizes = {"sharedRootHandoff": (1, 1), "forcedReadWriteConflict": (2, 1),
                      "parallelAbort": (10, 10), "staticUpdate": (4, 10000)}
    for variant, path in zip(VARIANTS, paths):
        document = load_json(path)
        if not document["full_source_rounds"]:
            raise ValueError(f"Reduced-round concurrency run cannot satisfy the source ledger: {path}")
        expected = {(scenario, collector) for scenario in expected_scenarios
                    for collector in ("Copying", "DeferredReferenceCounting")}
        actual = {(result["scenario"], result["collector"]) for result in document["results"]}
        if actual != expected or len(actual) != len(document["results"]):
            raise ValueError(f"Incomplete concurrency scenario matrix: {path}")
        for result in document["results"]:
            if (result["workers"], result["rounds"]) != expected_sizes[result["scenario"]]:
                raise ValueError(f"Incorrect concurrency workload size: {path}#{result['scenario']}")
            if result["status"] == "passed":
                workers, rounds = expected_sizes[result["scenario"]]
                expected_commits = 90 if result["scenario"] == "parallelAbort" else workers * rounds
                expected_aborts = 10 if result["scenario"] == "parallelAbort" else 0
                counts = result["counts"]
                if (len(counts) != workers or any(worker["error"] for worker in counts)
                        or sum(worker["committed"] for worker in counts) != expected_commits
                        or sum(worker["user_aborts"] for worker in counts) != expected_aborts
                        or result["first_reads_at_rendezvous"] != workers
                        or result["peak_overlapping_calls"] < workers):
                    raise ValueError(f"Incomplete successful concurrency execution: {path}#{result['scenario']}")
        matrix[variant] = document
    return matrix


def concurrency_result(source, matrix):
    results = {}
    counts = Counter()
    for variant, document in matrix.items():
        outcomes = [result for result in document["results"] if result["source"] == source]
        if len(outcomes) != 2:
            raise ValueError(f"Missing concurrency source mapping: {source}")
        for result in outcomes:
            counts[result["status"]] += 1
        results[variant] = {"evidence": f"results-concurrency-{variant}.json", "outcomes": outcomes}
    return {"status": "passed" if set(counts) == {"passed"} else "concurrency_failure",
            "counts": dict(sorted(counts.items())), "variants": results}


def generate():
    inventory, workloads = source_inventory()
    manifest = load_json(ROOT / "pilot/cases.json")
    main_matrix = results_matrix("", [case["export"] for case in manifest["cases"]])
    bounds_matrix = results_matrix("bounds", ["lowerBound", "upperBound"])
    index_matrix = results_matrix("index", list(INDEX_EXPORTS.values()))
    concurrent = concurrency_matrix()
    mappings = {}
    for case in manifest["cases"]:
        for source in case["sources"]:
            mappings.setdefault(manifest["source_prefix"] + source, []).append(case)
    rows = []
    for entry in sorted(inventory["junit"], key=lambda value: value["path"]):
        for method in entry["methods"]:
            source = f"{entry['path']}#{method}"
            cases = mappings.get(source, [])
            if cases:
                exports = [case["export"] for case in cases]
                kotlin = kotlin_result(exports, main_matrix)
                category = cases[0]["category"]
                notes = " ".join(case["adaptation"] for case in cases)
                if any(case["kind"] == "partial" for case in cases):
                    kotlin["probe_status"] = kotlin["status"]
                    kotlin["status"] = "partial"
            elif entry["path"] == INDEX_PATH:
                exports = [INDEX_EXPORTS[method]]
                kotlin = kotlin_result(exports, index_matrix)
                category = "utility"
                notes = "Independent Kotlin map/sorted-key facade, not a Java backend port. Rust BTreeMap oracle; fixed seed; original 10,000-iteration loops retained. One repetition per collector for randomTest; three otherwise."
            elif method == "testArrayOutofBoundAccess":
                exports = ["lowerBound", "upperBound"]
                kotlin = kotlin_result(exports, bounds_matrix)
                category = "exception_contract"
                notes = "Both negative and upper-bound indices retain the expectation of a catchable IndexOutOfBoundsException. Runtime traps are failures, not successful exception tests."
            elif concurrent is not None and entry["path"].endswith(("/ParallelAbortTest.java", "/parallel/StaticUpdate.java")):
                exports = ["cappedAttempt" if method == "testPrallelAbort" else "updateAttempt"]
                kotlin = concurrency_result(source, concurrent)
                category = "concurrency"
                notes = "Real OS worker threads with separate Stores and one explicit shared file-backed runtime. Persistent root IDs are rebound before Kotlin startup. Host retries only known conflicts, never explicit user aborts or arbitrary traps. Original worker/round counts retained. Passing requires exact commit/abort totals, all final field assertions and retained aliases after GC; failed workers stop early, not counted as completed stress coverage."
            else:
                exports = []
                status, notes = disposition(entry)
                kotlin = {"status": status, "counts": {}, "variants": {}}
                category = "not_ported"
            rows.append({
                "source": source,
                "framework": entry.get("framework", "JUnit3"),
                "ant_base_selected": entry["ant_selected"],
                "category": category,
                "exports": exports,
                "kotlin": kotlin,
                "java": {backend: baseline_result(entry, method, backend) for backend in BACKENDS},
                "notes": notes,
            })
    expected = {f"{entry['path']}#{method}" for entry in inventory["junit"] for method in entry["methods"]}
    if {row["source"] for row in rows} != expected or len(rows) != len(expected):
        raise ValueError("Ledger has missing or duplicate source methods.")
    kotlin_summary = dict(sorted(Counter(row["kotlin"]["status"] for row in rows).items()))
    java_summary = {backend: dict(sorted(Counter(row["java"][backend]["status"] for row in rows).items()))
                    for backend in BACKENDS}
    invocations = {}
    for group, matrix in (("main", main_matrix), ("bounds", bounds_matrix), ("index", index_matrix)):
        invocations[group] = {}
        for variant, records in matrix.items():
            counts = Counter()
            for record in records.values():
                counts.update(record["counts"])
            invocations[group][variant] = dict(sorted(counts.items()))
    controls = {}
    for mode in ("development", "production"):
        filename = f"results-bounds-ordinary-default-{mode}.json"
        document = load_json(ROOT / filename)
        controls[mode] = {"evidence": filename, "counts": dict(sorted(Counter(
            result["status"] for result in document["results"]).items()))}
    artifacts = {}
    evidence_files = {record["evidence"] for matrix in (main_matrix, bounds_matrix, index_matrix)
                      for records in matrix.values() for record in records.values()}
    evidence_files.update(record["evidence"] for record in controls.values())
    if concurrent is not None:
        evidence_files.update(f"results-concurrency-{variant}.json" for variant in VARIANTS)
    for filename in sorted(evidence_files):
        path = ROOT / filename
        document = load_json(path)
        artifact = Path(document["artifact"])
        if not artifact.is_absolute():
            artifact = ROOT.parent.parent / artifact
        artifacts[path.name] = {"sha256": hashlib.sha256(artifact.read_bytes()).hexdigest(),
                                "artifact": document["artifact"]}
    document = {
        "upstream_revision": manifest["upstream_revision"],
        "source_classes": len(inventory["junit"]),
        "source_methods": len(rows),
        "kotlin_summary": kotlin_summary,
        "java_summary": java_summary,
        "invocations": invocations,
        "ordinary_bounds_controls": controls,
        "concurrency": concurrent,
        "artifact_hashes": artifacts,
        "rows": rows,
        "additional_exports": [case for case in manifest["cases"] if not case["sources"]],
        "workload_drivers": workloads,
    }
    (ROOT / "ledger.json").write_text(json.dumps(document, indent=2) + "\n")
    stream = io.StringIO()
    writer = csv.writer(stream)
    writer.writerow(["source", "framework", "kotlin", "category", "exports", *BACKENDS, "notes"])
    for row in rows:
        writer.writerow([row["source"], row["framework"], row["kotlin"]["status"], row["category"],
                         ";".join(row["exports"]), *[row["java"][backend]["status"] for backend in BACKENDS], row["notes"]])
    (ROOT / "ledger.csv").write_text(stream.getvalue())
    lines = ["# Complete DeuceSTM test ledger", "", "See [report](report.md) for scope, limitations, and reproduction.", "",
             f"{len(rows)} declared JUnit methods in {len(inventory['junit'])} classes; one row per method.", "",
             "`passed` means an adapted behavioral port passed all four Kotlin configurations, not unchanged JVM implementation equivalence.",
             "`partial` means only part of the source contract is covered. Utility passes do not establish STM correctness.",
             "`concurrency_failure` means real worker execution or final invariants failed. See [concurrency report](concurrency-report.md).",
             "`not_run_class_timeout` means no method completion was reported before its class process was terminated.", "",
             "| Source method (`src/test/org/deuce/` prefix omitted) | Kotlin | NOrec | TL2 | TL2CM | LSA |",
             "| --- | --- | --- | --- | --- | --- |"]
    for row in rows:
        label = row["source"].removeprefix("src/test/org/deuce/")
        lines.append("| `" + label + "` | " + row["kotlin"]["status"] + " | " +
                     " | ".join(row["java"][backend]["status"] for backend in BACKENDS) + " |")
    lines.extend(["", "## Non-JUnit workload drivers", "",
                  "These were compiled in the original Java build, not run as complete workloads. The linked-list Kotlin probes are narrower, separately labelled checks.", "",
                  "| Source | Kind | Status |", "| --- | --- | --- |"])
    for workload in workloads:
        lines.append(f"| `{workload['source']}` | {workload['kind']} | {workload['status']} |")
    (ROOT / "ledger.md").write_text("\n".join(lines) + "\n")
    print(json.dumps({key: document[key] for key in ("source_classes", "source_methods", "kotlin_summary", "java_summary", "invocations", "ordinary_bounds_controls")}, indent=2))


if __name__ == "__main__":
    generate()
