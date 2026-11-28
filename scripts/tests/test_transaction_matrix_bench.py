import argparse
import importlib.util
import json
import math
from pathlib import Path
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).parents[1] / "transaction-matrix-bench.py"
SPEC = importlib.util.spec_from_file_location("transaction_matrix_bench", SCRIPT)
matrix = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = matrix
SPEC.loader.exec_module(matrix)


def selection(**overrides):
    args = argparse.Namespace(
        visibility=list(matrix.VISIBILITY),
        addressing=list(matrix.ADDRESSING),
        logging=list(matrix.LOGGING),
        cc=list(matrix.CC),
        builds=None,
        data_kinds=list(matrix.DATA_KINDS),
        workloads=sorted({w for ws in matrix.WORKLOADS.values() for w in ws}),
        read_ratios=[0, 50, 95],
        gc=["off", "on"],
        workers=[1, 2, 4, 8, 16],
    )
    for key, value in overrides.items():
        setattr(args, key, value)
    return args


class MatrixBenchTests(unittest.TestCase):
    def test_every_build_has_one_cc_and_its_axes(self):
        builds = matrix.all_builds()
        self.assertEqual(48, len(builds))
        for build in builds:
            features = matrix.features_for(build)
            axes = matrix.parse_build_name(build)
            self.assertEqual(1, len([f for f in features if f.startswith("transaction-cc-")]))
            self.assertEqual(axes["visibility"] == "mvcc", "transaction-mvcc" in features)
            self.assertEqual(axes["addressing"] == "offset", "transaction-address-offset" in features)
            self.assertEqual(axes["logging"] == "undo", "transaction-logging-undo" in features)
            self.assertEqual(axes["logging"] == "redo", "transaction-logging-redo" in features)
            self.assertIn("transaction-storage-optane", features)
            self.assertEqual(list(matrix.BASE_FEATURES), features[: len(matrix.BASE_FEATURES)])

    def test_object_gc_cells_with_several_workers_are_listed_not_admitted(self):
        cells = matrix.cells_for(["sv-table-zero-lockbased"], selection())
        not_admitted = [c for c in cells if c["not_admitted"]]
        self.assertTrue(not_admitted)
        for cell in cells:
            expected = cell["data_kind"] == "object" and cell["gc"] and cell["workers"] > 1
            self.assertEqual(expected, cell["not_admitted"] is not None, cell["cell"])
        # Linear memory has no read-ratio axis; objects have no read-only workload.
        self.assertTrue(all(c["read_ratio"] is None for c in cells if c["data_kind"] == "linear-memory"))
        self.assertFalse(any(c["workload"] == "read-only" for c in cells if c["data_kind"] == "object"))
        self.assertEqual(len(cells), len({c["cell"] for c in cells}))

    def test_paired_ratio_uses_shared_repetitions(self):
        point, (low, high) = matrix.paired_ratio_ci({0: 20.0, 1: 22.0, 2: 18.0}, {0: 10.0, 1: 11.0, 2: 9.0, 3: 99.0})
        self.assertAlmostEqual(2.0, point)
        self.assertAlmostEqual(2.0, low)
        self.assertAlmostEqual(2.0, high)

    def test_bootstrap_interval_contains_the_median(self):
        samples = [10.0, 11.0, 12.0, 13.0, 30.0]
        low, high = matrix.bootstrap_ci(samples)
        self.assertLessEqual(low, 12.0)
        self.assertGreaterEqual(high, 12.0)
        self.assertEqual((None, None), matrix.bootstrap_ci([1.0]))

    def test_failures_are_classified(self):
        self.assertEqual("invariant-failed", matrix.classify_failure("invariant violated: x"))
        self.assertEqual("timeout", matrix.classify_failure("cell watchdog timed out"))
        self.assertEqual("error", matrix.classify_failure("boom"))
        self.assertEqual(
            "log-exhausted",
            matrix.classify_failure("worker worker-0 failed: transactional DAX PMEM block region is out of contiguous chunks"),
        )

    def test_named_plans_have_the_approved_shape(self):
        def plan(name, **explicit):
            args = argparse.Namespace(plan=[name], builds=None, warmup_ms=None, measure_ms=None, **explicit)
            return [c for c in matrix.selected_cells(args) if not c["not_admitted"]]

        core = plan("A")
        self.assertEqual(12, len({c["build"] for c in core}))
        self.assertEqual({"lockbased"}, {c["cc"] for c in core})
        self.assertEqual(180, len(core))  # 12 builds x (object r0, r95, linear memory) x 5 worker counts
        self.assertEqual({0, 95, None}, {c["read_ratio"] for c in core})
        self.assertFalse(any(c["gc"] for c in core))
        cc = plan("B")
        self.assertEqual(24, len({c["build"] for c in cc}))
        self.assertEqual({"table"}, {c["addressing"] for c in cc})
        self.assertEqual({"hot-key", "bank", "write-skew"}, {c["workload"] for c in cc})
        self.assertEqual({"object"}, {c["data_kind"] for c in cc})
        self.assertEqual(216, len(cc))
        offset = plan("C")
        self.assertEqual(12, len({c["build"] for c in offset}))
        self.assertEqual({("sv", "offset")}, {(c["visibility"], c["addressing"]) for c in offset})
        self.assertEqual({4, 16}, {c["workers"] for c in offset})
        gc = plan("D")
        self.assertEqual(24, len(gc))
        self.assertEqual({True, False}, {c["gc"] for c in gc})
        self.assertEqual({1}, {c["workers"] for c in gc})
        self.assertGreater(gc[0]["params"]["measure_ms"], core[0]["params"]["measure_ms"])
        # The approved plan is the four parts; cell ids carry the part, so
        # the cell A and D both measure stays two cells.
        everything = plan("reduced")
        self.assertEqual(len(core) + len(cc) + len(offset) + len(gc), len(everything))
        self.assertEqual(len(everything), len({c["cell"] for c in everything}))
        self.assertEqual(2220, sum(c["params"]["repetitions"] for c in everything))
        # An explicit option narrows a part; it never widens it.
        narrowed = plan("B", visibility=["sv"], workers=[16, 2])
        self.assertEqual({"sv"}, {c["visibility"] for c in narrowed})
        self.assertEqual({16}, {c["workers"] for c in narrowed})
        # Without a plan the defaults are the whole grid.
        grid = matrix.selected_cells(argparse.Namespace(plan=None, builds=None))
        self.assertEqual(7680, len(grid))
        self.assertEqual({None}, {c["params"]["repetitions"] for c in grid})

    def test_rank_with_ties_orders_and_flags_overlapping_intervals(self):
        values = {
            "fast": {0: 100.0, 1: 101.0, 2: 99.0, 3: 100.0, 4: 102.0},
            "close": {0: 100.5, 1: 98.0, 2: 99.5, 3: 101.0, 4: 97.0},
            "slow": {0: 50.0, 1: 51.0, 2: 49.0, 3: 50.0, 4: 52.0},
        }
        rows = matrix.rank_with_ties(values)
        self.assertEqual(["fast", "close", "slow"], [r["build"] for r in rows])
        self.assertEqual([2], rows[0]["ties"])
        self.assertEqual([1], rows[1]["ties"])
        self.assertEqual([], rows[2]["ties"])
        latency = matrix.rank_with_ties({"a": {0: 5.0}, "b": {0: 3.0}}, higher_is_better=False)
        self.assertEqual(["b", "a"], [r["build"] for r in latency])
        self.assertEqual([], latency[0]["ties"])  # one repetition: point intervals, distinct

    def test_rank_scaling_uses_the_paired_ratio(self):
        cells = {
            "scales": {1: {0: 10.0, 1: 10.0}, 16: {0: 80.0, 1: 80.0}},
            "flat": {1: {0: 10.0, 1: 10.0}, 16: {0: 11.0, 1: 11.0}},
            "no-one-worker": {16: {0: 99.0}},
        }
        rows = matrix.rank_scaling(cells, 1, 16)
        self.assertEqual(["scales", "flat"], [r["build"] for r in rows])
        self.assertAlmostEqual(8.0, rows[0]["median"])

    def test_overall_score_is_the_geometric_mean_of_normalised_throughput(self):
        workloads = {
            "w1": {"a": {0: 100.0}, "b": {0: 50.0}, "c": {0: 25.0}},
            "w2": {"a": {0: 10.0}, "b": {0: 40.0}, "c": {0: 40.0}},
        }
        result = matrix.overall_scores(workloads)
        scores = {r["build"]: r["score"] for r in result["rows"]}
        self.assertAlmostEqual(math.sqrt(1.0 * 0.25), scores["a"])
        self.assertAlmostEqual(math.sqrt(0.5 * 1.0), scores["b"])
        self.assertAlmostEqual(math.sqrt(0.25 * 1.0), scores["c"])
        self.assertEqual("b", result["rows"][0]["build"])
        # One repetition: no interval, so no claim of separation.
        self.assertIsNone(result["rows"][0]["ci"][0])
        self.assertFalse(result["separation"]["separated"])

    def test_overall_score_separates_only_with_non_overlapping_resamples(self):
        noisy = {r: v for r, v in enumerate([90.0, 110.0, 95.0, 105.0, 100.0])}
        workloads = {
            "w1": {"best": {r: 2 * v for r, v in noisy.items()}, "half": dict(noisy), "same": {r: 2 * noisy[(r + 1) % 5] for r in noisy}},
            "w2": {"best": dict(noisy), "half": {r: v / 2 for r, v in noisy.items()}, "same": {r: noisy[(r + 2) % 5] for r in noisy}},
        }
        result = matrix.overall_scores(workloads, resamples=500)
        order = [r["build"] for r in result["rows"]]
        self.assertEqual("half", order[-1])
        self.assertEqual({"best", "same"}, set(order[:2]))
        low, high = result["rows"][0]["ci"]
        self.assertLessEqual(low, result["rows"][0]["score"])
        self.assertGreaterEqual(high, result["rows"][0]["score"])
        # best and same have the same medians and differ only by which
        # repetition drew which noise: not separated.
        self.assertFalse(result["separation"]["separated"])
        clear = matrix.overall_scores({"w": {"x": {0: 100.0, 1: 101.0, 2: 99.0}, "y": {0: 50.0, 1: 52.0, 2: 49.0}}}, resamples=500)
        self.assertEqual("x", clear["separation"]["first"])
        self.assertTrue(clear["separation"]["separated"])

    def test_overall_score_scores_only_combinations_on_every_workload(self):
        result = matrix.overall_scores({"w1": {"a": {0: 1.0}, "b": {0: 2.0}}, "w2": {"a": {0: 1.0}}})
        self.assertEqual(["a"], [r["build"] for r in result["rows"]])
        self.assertEqual(["b"], result["excluded"])
        self.assertIsNone(result["separation"])

    def test_best_section_ranks_excludes_failures_and_states_caveats(self):
        records = []
        for build, scale in (("sv-table-zero-lockbased", 3.0), ("sv-table-undo-lockbased", 2.0), ("sv-table-redo-lockbased", 1.0)):
            for workers in (1, 16):
                for rep in range(3):
                    records.append({
                        "record_type": "result", "status": "ok", "build": build, "plan_part": "A",
                        "data_kind": "object", "workload": "disjoint-writes", "read_ratio": 0, "gc": False,
                        "workers": workers, "rep": rep, "commits_per_s": scale * workers * (1 + rep / 100),
                        "p50_ns": 1000.0 / scale,
                    })
        records.append({
            "record_type": "result", "status": "invariant-failed", "build": "sv-table-redo-lockbased", "plan_part": "A",
            "data_kind": "object", "workload": "disjoint-writes", "read_ratio": 0, "gc": False, "workers": 16, "rep": 3,
        })
        text = "\n".join(matrix.best_section(records))
        self.assertIn("Overall pick (part A, GC off)", text)
        self.assertIn("| 1 | sv-table-zero-lockbased | 1.000", text)
        self.assertIn("Left out (failed runs): sv-table-redo-lockbased", text)
        self.assertNotIn("| sv-table-redo-lockbased | 1", text)
        self.assertIn("is statistically separated", text)
        self.assertIn("exclude Zero's deferred cost", text)
        self.assertIn("exactly one attached Store", text)

    def test_estimate_overhead_ignores_smoke_sized_logs(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "r.jsonl"
            lines = [
                {"record_type": "result", "status": "ok", "wall_seconds": 6.0 + 2.0, "warmup_ms": 1000, "measure_ms": 5000,
                 "data_kind": "object", "visibility": "sv", "workers": 4, "pmem_log_blocks": None},
                {"record_type": "result", "status": "ok", "wall_seconds": 0.25 + 0.5, "warmup_ms": 50, "measure_ms": 200,
                 "data_kind": "object", "visibility": "sv", "workers": 4, "pmem_log_blocks": 256},
            ]
            path.write_text("\n".join(json.dumps(line) for line in lines) + "\n")
            lookup, samples = matrix.overhead_model([path])
            self.assertEqual(1, samples)
            self.assertAlmostEqual(2.0, lookup({"data_kind": "object", "visibility": "mvcc", "workers": 4}))


if __name__ == "__main__":
    unittest.main()
