"""Synthetic outcomes exercise the analysis without a provider or generated code."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from . import analyze, protocol, runner
from .suite import tasks


def _fixture(split="heldout"):
    suite = {task.id: task for task in tasks(split)}
    rows = []
    for run in protocol.schedule(split):
        task = suite[run.task_id]
        row = runner._empty(run)
        row.update(first=True, final=True, first_visible=True, failure=None,
                   hidden=[True] * len(task.hidden), hidden_failures=[None] * len(task.hidden),
                   latency_ms=100, replay_ms=12, replay_passed=True, replay_matched=True)
        if run.path != "D":
            call = dict(input_sha256="1" * 64, output_sha256="2" * 64, repair=None,
                        input_tokens=10, output_tokens=5, cost_microusd=100)
            row["calls"].append(call)
            if run.path == "C" and not task.template:
                trace = dict(route="provider", **call)
                row.update(reuse_d=True, trace=[trace], auto_trace=[trace.copy()])
        row.update(runner._usage(row["calls"]))
        rows.append(row)
    return dict(schema=1, kind="measurement", split=split, freeze=protocol.verify_freeze(),
                pins=dict(model="test-only", runner_sha256="3" * 64, provider_sha256="4" * 64),
                pilot_sha256="5" * 64, runs=rows)


def _miss(row):
    row.update(first=False, final=False, first_failure="mismatch", failure="mismatch", replay_passed=False)
    row["hidden"][0] = False
    row["hidden_failures"][0] = "mismatch"


def _usage(row, **values):
    row["calls"][0].update(values)
    row.update(runner._usage(row["calls"]))


class Analysis(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.path = Path(root.name) / "results.json"
        self.data = _fixture()

    def report(self):
        self.path.write_text(json.dumps(self.data))
        return analyze.analyze(self.path)

    def test_cost_and_latency_limits_include_failures_and_repairs_but_exclude_replays(self):
        for row in self.data["runs"]:
            if row["path"] == "A" and row["repeat"] == 1:
                _miss(row)
            if row["path"] == "B":
                row.update(first_visible=False, first=False, first_failure="compiler", repaired=True,
                           repair_visible=True, latency_ms=125, replay_ms=1000)
                row["calls"].append(dict(row["calls"][0], repair="compiler", cost_microusd=80))
                row.update(runner._usage(row["calls"]))
        first_a = next(r for r in self.data["runs"] if r["path"] == "A")
        first_b = next(r for r in self.data["runs"] if r["path"] == "B")
        _usage(first_a, cost_microusd=120)
        _usage(first_b, cost_microusd=136)
        first_a["latency_ms"], first_b["latency_ms"] = 184, 230
        report = self.report()
        self.assertEqual("B", report["decision"]["preferred_path"])
        stats = report["overall"]["paths"]["B"]
        self.assertEqual((108, 216, 108), (stats["repairs"], stats["calls"], stats["final"]))
        self.assertEqual({"compiler": 108}, stats["first_failures"])
        self.assertEqual(1000, stats["mean_replay_ms"])
        effect = report["overall"]["comparisons"]["B-A"]
        self.assertEqual((1.20, 1.25, True), (effect["cost_ratio"], effect["latency_ratio"], effect["criteria_met"]))
        self.assertAlmostEqual(-2 / 3, effect["first"]["gain"])
        self.assertAlmostEqual(1 / 3, effect["final"]["gain"])
        for cost, latency in ((137, 230), (136, 231)):
            _usage(first_b, cost_microusd=cost)
            first_b["latency_ms"] = latency
            self.assertIsNone(self.report()["decision"]["preferred_path"])

    def test_restricted_language_effect_by_task_family_and_overall(self):
        for row in self.data["runs"]:
            if row["path"] in "AB" and row["repeat"] == 1:
                _miss(row)
        report = self.report()
        self.assertEqual("C", report["decision"]["preferred_path"])
        self.assertAlmostEqual(2 / 3, report["tasks"]["through"]["paths"]["B"]["final_rate"])
        for family in report["families"].values():
            self.assertEqual(12, family["paths"]["B"]["mixed_final_tasks"])
            self.assertEqual([1 / 3, 1 / 3], family["comparisons"]["C-B"]["final"]["interval"])

    def test_template_gain_reuses_only_verified_runs(self):
        templates = {task.id for task in tasks() if task.template}
        for row in self.data["runs"]:
            if row["task_id"] in templates and row["path"] != "D":
                _miss(row)
        report = self.report()
        self.assertEqual("D", report["decision"]["preferred_path"])
        self.assertEqual(342, report["scheduled_runs"])
        self.assertEqual(90, report["overall"]["paths"]["D"]["reused"])
        self.assertEqual(1 / 6, report["overall"]["comparisons"]["D-C"]["final"]["gain"])
        row = next(r for r in self.data["runs"] if r["reuse_d"])
        row["auto_trace"] = []
        with self.assertRaisesRegex(ValueError, "invalid D reuse"):
            self.report()
        row["reuse_d"] = False
        report = self.report()
        self.assertEqual(1, report["overall"]["missing_d"])
        self.assertNotIn("D", report["overall"]["paths"])
        self.assertIsNone(report["decision"]["preferred_path"])

    def test_cheaper_direct_rust_requires_complete_accounting(self):
        for row in self.data["runs"]:
            if row["path"] == "A":
                _usage(row, cost_microusd=50)
        self.assertEqual("A", self.report()["decision"]["preferred_path"])
        row = self.data["runs"][0]
        for field in runner.USAGE:
            _usage(row, **{field: None})
            self.assertIsNone(self.report()["decision"]["preferred_path"])
            _usage(row, **{field: 50})

    def test_original_and_edit_pair_by_repeat_and_replay_can_match_a_failure(self):
        for row in self.data["runs"]:
            if row["path"] == "A" and row["task_id"] == "through" and row["repeat"] == 1:
                _miss(row)
        report = self.report()
        original = report["tasks"]["through"]["paths"]["A"]
        self.assertEqual((1, 3), (original["regressions"], original["original_passes"]))
        stats = report["overall"]["paths"]["A"]
        self.assertEqual((107, 108), (stats["replay_passed"], stats["replay_matched"]))
        self.assertEqual("hidden mismatch", report["decision"]["next_failure"])
        self.assertIsNone(report["decision"]["preferred_path"])

    def test_cluster_resampling_keeps_opposite_effects_together_and_weights_tasks_equally(self):
        group = tuple(task for task in tasks() if task.id in {"below", "through", "alternating"})
        summaries = {}
        for task, gain in zip(group, [3, -3, 3], strict=True):
            summaries[task.id] = dict(paths={"A": dict(final=max(0, -gain), runs=3), "B": dict(final=max(0, gain))})
        result = analyze._paired(group, summaries, "B-A", "final", protocol.policy())
        self.assertEqual(dict(gain=1 / 3, interval=[0, 1]), result)
        self.assertEqual(result, analyze._paired(group, summaries, "B-A", "final", protocol.policy()))

    def test_undefined_ratios_stop_decisions(self):
        for row in self.data["runs"]:
            if row["path"] == "A":
                _miss(row)
        report = self.report()
        self.assertIsNone(report["overall"]["paths"]["A"]["microusd_per_correct"])
        self.assertIsNone(report["overall"]["comparisons"]["B-A"]["criteria_met"])
        self.assertIsNone(report["decision"]["preferred_path"])

    def test_pilot_and_control_remain_descriptive_even_when_effects_are_large(self):
        for split, kind in (("pilot", "measurement"), ("heldout", "control")):
            self.data = _fixture(split)
            if kind == "control":
                self.data.update(kind=kind, pins=dict(model="offline-controls"))
            for row in self.data["runs"]:
                if row["path"] == "A" and row["repeat"] == 1:
                    _miss(row)
            report = self.report()
            self.assertIsNone(report["decision"]["preferred_path"])
            self.assertIsNone(report["decision"]["next_failure"])
            self.assertIsNone(report["overall"]["comparisons"]["B-A"]["criteria_met"])
            note = analyze.note(report)
            self.assertIn("deferred", note)
            self.assertIn("A uses prose", note)
            self.assertEqual(kind == "control", "No model requests were made" in note)
            self.assertEqual(sum(len(row["calls"]) for row in self.data["runs"]), report["scheduled_calls"])

    def test_invalid_scores_replay_usage_and_schedule_fail_closed(self):
        row = self.data["runs"][0]
        for key, value in (("first", False), ("replay_passed", False), ("latency_ms", -1), ("failure", "timeout")):
            original = row[key]
            row[key] = value
            with self.assertRaises(ValueError):
                self.report()
            row[key] = original
        _usage(row, cost_microusd=-1)
        with self.assertRaisesRegex(ValueError, "cost_microusd"):
            self.report()
        self.data["runs"].pop()
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.report()

    def test_interrupted_request_counts_as_a_failure_without_replay_or_known_cost(self):
        row = self.data["runs"][0]
        row.update(first_visible=False, first=False, final=False, failure="interrupted", hidden=[], hidden_failures=[],
                   replay_ms=None, replay_passed=None, replay_matched=None)
        _usage(row, input_tokens=None, output_tokens=None, cost_microusd=None)
        report = self.report()
        path = report["overall"]["paths"]["A"]
        self.assertEqual((108, 107), (path["runs"], path["replays"]))
        self.assertEqual({"interrupted": 1}, path["first_failures"])
        self.assertIsNone(path["microusd_per_correct"])
        self.assertIsNone(report["decision"]["preferred_path"])
        self.assertIsNone(report["decision"]["next_failure"])

    def test_measurements_need_a_model_and_pilot_fingerprint(self):
        del self.data["pilot_sha256"]
        with self.assertRaises(ValueError):
            self.report()
        self.data["pilot_sha256"] = "5" * 64
        self.data["pins"]["model"] = ""
        with self.assertRaises(ValueError):
            self.report()

    def test_cli_returns_json_and_rejects_invalid_logs_without_echoing_contents(self):
        expected = self.report()
        command = [sys.executable, "-B", "-m", "benchmarks.analyze", str(self.path), "--json"]
        self.assertEqual(expected, json.loads(subprocess.check_output(command)))
        self.path.write_text("private")
        result = subprocess.run(command, capture_output=True)
        self.assertNotEqual(0, result.returncode)
        self.assertEqual(b"", result.stdout)
        self.assertNotIn(b"private", result.stderr)
