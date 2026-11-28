import argparse
import importlib.util
from pathlib import Path
import sys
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


if __name__ == "__main__":
    unittest.main()
