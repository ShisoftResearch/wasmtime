"""Sidecar provenance/failure tests. No test here invokes Cargo or rustc."""
import contextlib
import io
import json
from pathlib import Path
import runpy
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

DRIVER = Path(__file__).with_name("native_qualify.py").resolve()


class QualificationTests(unittest.TestCase):
    def setUp(self):
        loaded = runpy.run_path(str(DRIVER), run_name="qualification_sidecar_test")
        self.ns = loaded["main"].__globals__
        self.root = self.ns["DEFAULT_ROOT"]
        self.temporary = tempfile.TemporaryDirectory(prefix="native-qualification-test-")
        self.addCleanup(self.temporary.cleanup)
        self.base = Path(self.temporary.name)

    def test_all_profiles_are_full_by_default_and_diagnostics_keep_reference_support(self):
        _, values = self.ns["matrix"](self.root)
        self.assertEqual(len(values["PROFILES"]), 12)
        full = []
        for name in values["PROFILES"]:
            default = self.ns["command"](self.root, self.base / "target", name, values, 4, 4)
            self.assertEqual(default["filters"], [])
            self.assertNotIn("--skip", default["command"])
            case = self.ns["command"](self.root, self.base / "target", name, values, 4, 4, full_suite=False)
            self.assertNotIn("--skip", case["command"])
            if not case["filters"]:
                full.append(name)
            else:
                self.assertTrue(set(values["BASE"]) <= set(case["filters"]))
                if name.startswith("reference-"):
                    self.assertFalse(set(values["REGRESSION"]) & set(case["filters"]))
                else:
                    self.assertTrue(set(values["REGRESSION"]) <= set(case["filters"]))
                self.assertIn("recovery::control::semantic::tests::selection::", case["filters"])
                self.assertNotIn("recovery::control::semantic::tests::", case["filters"])
        self.assertEqual(set(full), {"all-table", "all-table-mvcc"})

    def test_expected_panics_are_recorded_as_executed_tests(self):
        tests, _, failures = self.ns["parsed_tests"]("test runtime::expected - should panic ... ok\n")
        self.assertEqual(tests, {"runtime::expected": "ok"})
        self.assertEqual(failures, [])

    def test_nested_child_failure_summary_does_not_replace_last_parent_summary(self):
        log = (
            "test child::selected ... FAILED\n"
            "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 2254 filtered out; finished in 0.02s\n"
            "test parent::selected ... FAILED\n"
            "test result: FAILED. 2204 passed; 31 failed; 20 ignored; 0 measured; 0 filtered out; finished in 32.38s\n"
        )
        _, counts, _ = self.ns["parsed_tests"](log)
        self.assertEqual(counts, {"passed": 2204, "failed": 31, "ignored": 20, "filtered_out": 0})

    def test_last_parent_summary_wins_after_multiple_differing_child_summaries(self):
        log = (
            "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 2254 filtered out; finished in 0.02s\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 2254 filtered out; finished in 0.01s\n"
            "test result: ok. 2239 passed; 0 failed; 23 ignored; 0 measured; 0 filtered out; finished in 40.58s\n"
        )
        _, counts, _ = self.ns["parsed_tests"](log)
        self.assertEqual(counts, {"passed": 2239, "failed": 0, "ignored": 23, "filtered_out": 0})

    def test_final_failure_footer_excludes_nested_crash_child_names(self):
        log = (
            "test parent::crash ... FAILED\n\nfailures:\n\n"
            "---- parent::crash stdout ----\n"
            "test child::entry ... FAILED\n\nfailures:\n\n"
            "---- child::entry stdout ----\nchild failure\n\n"
            "failures:\n    child::entry\n\n"
            "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 2254 filtered out; finished in 0.02s\n\n"
            "failures:\n    parent::crash\n\n"
            "test result: FAILED. 2204 passed; 1 failed; 20 ignored; 0 measured; 0 filtered out; finished in 32.38s\n"
        )
        tests, counts, failed = self.ns["parsed_tests"](log)
        self.assertEqual(failed, ["parent::crash"])
        self.assertEqual(counts, {"passed": 2204, "failed": 1, "ignored": 20, "filtered_out": 0})
        self.assertEqual(tests["child::entry"], "FAILED")  # raw observations retained

    def oracle_input_repository(self):
        root = self.base / "input-repository"
        root.mkdir()
        subprocess.run(["git", "init", "-q", str(root)], check=True, capture_output=True)
        files = {
            "src/lib.rs": "// native input\n",
            "Cargo.toml": "# manifest input\n",
            "tests/transaction_gc_scan_oracle/oracle.py": "# reference input\n",
            "tests/transaction_gc_scan_oracle/helpers/compare.py": "# imported helper\n",
            "tests/transaction_gc_scan_oracle/adapter_fixtures.jsonl": '{"case":1}\n',
            "tests/transaction_gc_scan_oracle/adapter_fixtures_offset.jsonl": '{"case":2}\n',
            "tests/transaction_gc_scan_oracle/evidence.json": '{"not_an_input":true}\n',
            "experiments/results.jsonl": '{"not_an_input":true}\n',
            "experiments/report.py": "# not an oracle input\n",
        }
        for name, text in files.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        subprocess.run(["git", "-C", str(root), "add", "."], check=True, capture_output=True)
        return root

    def test_inputs_include_scoped_oracle_dependencies_and_both_fixture_sets_only(self):
        root = self.oracle_input_repository()
        manifest = self.ns["inputs"](root)
        self.assertEqual(set(manifest), {
            "src/lib.rs", "Cargo.toml",
            "tests/transaction_gc_scan_oracle/oracle.py",
            "tests/transaction_gc_scan_oracle/helpers/compare.py",
            "tests/transaction_gc_scan_oracle/adapter_fixtures.jsonl",
            "tests/transaction_gc_scan_oracle/adapter_fixtures_offset.jsonl",
        })
        for name, digest in manifest.items():
            self.assertEqual(digest, self.ns["sha"]((root / name).read_bytes()))

    def test_changed_oracle_fixture_invalidates_the_executed_source_freeze(self):
        root = self.oracle_input_repository()
        before = self.ns["inputs"](root)
        fixture = root / "tests/transaction_gc_scan_oracle/adapter_fixtures_offset.jsonl"
        fixture.write_text('{"case":3}\n')
        after = self.ns["inputs"](root)
        self.assertNotEqual(before, after)
        changed = {name for name in before if before[name] != after[name]}
        self.assertEqual(changed, {"tests/transaction_gc_scan_oracle/adapter_fixtures_offset.jsonl"})
        log = "test runtime::fixture ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
        result, report = self.execute_fake(0, log, [before, before, after])
        self.assertEqual(result, 1)
        self.assertFalse(report["cases"][0]["source_unchanged"])
        self.assertEqual(report["cases"][0]["status"], "failed")

    def test_inputs_keep_deleted_oracle_assets_and_discover_untracked_python(self):
        root = self.oracle_input_repository()
        deleted = "tests/transaction_gc_scan_oracle/adapter_fixtures.jsonl"
        (root / deleted).unlink()
        added = "tests/transaction_gc_scan_oracle/new_reference.py"
        (root / added).write_text("# untracked input\n")
        manifest = self.ns["inputs"](root)
        self.assertIsNone(manifest[deleted])
        self.assertEqual(manifest[added], self.ns["sha"]((root / added).read_bytes()))

    def test_repository_output_is_rejected(self):
        with self.assertRaises(ValueError):
            self.ns["external"](str(self.root / "qualify-output"), self.root)

    def execute_fake(self, code, log, snapshots, baseline=None):
        """Exercise output/failure paths using an in-process fake subprocess."""
        output = self.base / "output"
        args = ["--execute", "--output-dir", str(output), "--target-dir", str(self.base / "target"), "--profiles", "all-offset"]
        if baseline is not None:
            ledger = self.base / "historical-full-failures.log"
            ledger.write_text(baseline)
            args += ["--baseline-failure-log", str(ledger)]
        def fake_git(root, *args):
            return str(root / ".git").encode() if args[-1] == "--git-common-dir" else b"fixture-head\n"
        def fake_run(command, **kwargs):
            self.assertEqual(command[:2], ["cargo", "test"])
            kwargs["stdout"].write(log)
            return SimpleNamespace(returncode=code)
        def fake_version(command, **kwargs):
            self.assertIn(command[0], ("cargo", "rustc"))
            return "fixture-version\n"
        with patch.dict(self.ns, {"inputs": unittest.mock.Mock(side_effect=snapshots), "git": fake_git}), \
             patch.object(subprocess, "run", side_effect=fake_run), \
             patch.object(subprocess, "check_output", side_effect=fake_version), \
             contextlib.redirect_stdout(io.StringIO()):
            result = self.ns["main"](args)
        return result, json.loads((output / "report.json").read_text())

    def test_known_failed_test_never_becomes_green_and_log_is_preserved(self):
        log = "test runtime::fixture ... FAILED\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
        result, report = self.execute_fake(101, log, [{"x.rs": "a"}] * 3, log)
        self.assertEqual(result, 1)
        case = report["cases"][0]
        self.assertEqual(case["status"], "failed")
        self.assertEqual(case["failed_names"], ["runtime::fixture"])
        self.assertEqual(case["baseline_comparison"]["common_failed"], ["runtime::fixture"])
        self.assertEqual(Path(case["log"]).read_text(), log)

    def test_green_process_with_changed_source_is_failure(self):
        log = "test runtime::fixture ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
        result, report = self.execute_fake(0, log, [{"x.rs": "a"}, {"x.rs": "a"}, {"x.rs": "b"}])
        self.assertEqual(result, 1)
        self.assertFalse(report["cases"][0]["source_unchanged"])
        self.assertEqual(report["failed_profiles"], ["all-offset"])

    def test_child_only_filtered_success_cannot_qualify_full_parent_suite(self):
        log = "test child::fixture ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 2254 filtered out; finished in 0.02s\n"
        result, report = self.execute_fake(0, log, [{"x.rs": "a"}] * 3)
        self.assertEqual(result, 1)
        self.assertEqual(report["cases"][0]["counts"]["filtered_out"], 2254)
        self.assertEqual(report["cases"][0]["status"], "failed")

    def test_empty_positive_selection_is_failure(self):
        log = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 99 filtered out; finished in 0.00s\n"
        result, report = self.execute_fake(0, log, [{"x.rs": "a"}] * 3)
        self.assertEqual(result, 1)
        self.assertEqual(report["cases"][0]["status"], "failed")


if __name__ == "__main__":
    unittest.main()
