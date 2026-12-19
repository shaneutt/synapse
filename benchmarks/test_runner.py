"""Exercise real compilation and case isolation with deterministic local fixtures."""

import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from . import controls, execution, protocol, runner
from .suite import tasks
from .transport import BudgetExceeded, ProviderError

PILOT = {task.id: task for task in tasks("pilot")}


class Evaluation(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.prompts = []
        self.limits = []

    def evaluate(self, task, path, *replies):
        answers = iter(replies)

        def respond(prompt, **limits):
            self.prompts.append(prompt)
            self.limits.append(limits)
            value = next(answers)
            if isinstance(value, Exception):
                raise value
            return dict(text=value, input_tokens=50, output_tokens=25, cost_microusd=7)

        run = protocol.Run(task.id, path, 1)
        return runner.evaluate(self.root, task, run, respond)

    def test_direct_rust_checks_public_signatures_and_uses_real_api(self):
        task = PILOT["pilot_tiles"]
        correct = controls.rust(task)
        row = self.evaluate(task, "A", correct.replace("pub fn", "fn"), correct)
        self.assertFalse(row["first"])
        self.assertTrue(row["final"])
        self.assertTrue(row["replay_passed"])
        self.assertIn("Compiler error", self.prompts[1])
        self.assertIn("crate::tiles", self.prompts[0])
        self.assertIn(task.prose, self.prompts[0])
        self.assertTrue((self.root / execution.digest(correct)).is_file())
        self.assertEqual("compiler", row["first_failure"])
        self.assertEqual(14, row["cost_microusd"])

    def test_structured_rust_checks_all_pipeline_steps(self):
        task = PILOT["pilot_pipeline"]
        code = controls.rust(task)
        row = self.evaluate(task, "B", code.replace("losses", "missing"), code)
        self.assertIn(task.intent, self.prompts[0])
        self.assertIn("losses", self.prompts[1])
        self.assertEqual((False, True, True), (row["first"], row["final"], row["replay_matched"]))
        self.assertNotIn("15129", str(self.prompts))

    def test_application_repair_uses_only_visible_examples(self):
        task = PILOT["pilot_echo"]
        correct = controls.rust(task)
        row = self.evaluate(task, "A", correct.replace(" 0 }", " 7 }"), correct)
        self.assertEqual((False, True, True), (row["first"], row["repair_visible"], row["final"]))
        self.assertIn("Public example failed", self.prompts[1])
        self.assertNotIn("violet", str(self.prompts))
        self.assertEqual("example", row["calls"][1]["repair"])

    def test_compiler_repair_spends_the_allowance_across_the_pipeline(self):
        task = PILOT["pilot_pipeline"]
        row = self.evaluate(task, "C", "invalid", *task.reference)
        self.assertEqual((False, True, True), (row["first"], row["final"], row["reuse_d"]))
        self.assertEqual([None, "compiler", None], [call["repair"] for call in row["calls"]])
        self.assertEqual([execution.digest(p) for p in self.prompts], [a["input_sha256"] for a in row["trace"]])
        self.assertEqual((150, 75, 21), (row["input_tokens"], row["output_tokens"], row["cost_microusd"]))
        self.assertEqual(execution.LIMITS["max_input_tokens"] - 100, self.limits[-1]["max_input_tokens"])
        self.assertEqual(execution.LIMITS["max_output_tokens"] - 50, self.limits[-1]["max_output_tokens"])
        self.assertNotIn("15129", str(self.prompts))

    def test_failed_repair_cannot_get_another_call(self):
        task = PILOT["keep_negative"]
        wrong = task.reference[0].replace("x < 0", "x > 0")
        row = self.evaluate(task, "C", "invalid", wrong)
        self.assertEqual((False, False, "mismatch"), (row["first"], row["final"], row["failure"]))
        self.assertEqual(2, len(row["calls"]))
        self.assertIsNone(row["replay_ms"])
        self.assertEqual([], row["hidden"])
        row = self.evaluate(task, "C", wrong, "invalid")
        self.assertEqual((False, "compiler"), (row["final"], row["failure"]))
        self.assertEqual(2, len(row["calls"]))

    def test_visible_correction_retains_original_and_actual_repair_prompt_digests(self):
        task = PILOT["keep_negative"]
        wrong = task.reference[0].replace("x < 0", "x > 0")
        row = self.evaluate(task, "C", wrong, *task.reference)
        self.assertEqual((False, True, True), (row["first"], row["final"], row["reuse_d"]))
        self.assertEqual([execution.digest(p) for p in self.prompts], [a["input_sha256"] for a in row["trace"]])
        self.assertEqual([None, "example"], [call["repair"] for call in row["calls"]])
        self.assertNotIn("-971", str(self.prompts))

    def test_an_interrupted_correction_cannot_justify_reusing_a_partial_trace(self):
        task = PILOT["keep_negative"]
        wrong = task.reference[0].replace("x < 0", "x > 0")
        row = self.evaluate(task, "C", wrong, subprocess.TimeoutExpired("request", 1))
        self.assertEqual(("timeout", 2, 1), (row["failure"], len(row["calls"]), len(row["trace"])))
        self.assertFalse(row["reuse_d"])
        self.assertIsNone(row["cost_microusd"])

    def test_hidden_mismatch_is_terminal_and_replays_independently(self):
        task = PILOT["pilot_echo"]
        row = self.evaluate(task, "C", *task.mutant)
        self.assertTrue(row["first_visible"])
        self.assertFalse(row["final"])
        self.assertEqual([False, True], row["hidden"])
        self.assertIsNone(row["repair_visible"])
        self.assertTrue(row["replay_matched"])
        self.assertFalse(row["replay_passed"])
        self.assertEqual(1, len(self.prompts))
        self.assertNotIn("violet", self.prompts[0])

    def test_template_is_a_real_zero_call_and_not_reused_from_model_only(self):
        task = PILOT["keep_positive"]
        model = self.evaluate(task, "C", *task.reference)
        auto = self.evaluate(task, "D")
        self.assertTrue(model["final"] and auto["final"])
        self.assertFalse(model["reuse_d"])
        self.assertEqual("provider", model["trace"][0]["route"])
        self.assertEqual("template", auto["trace"][0]["route"])
        self.assertEqual(([], 0, 0), (auto["calls"], auto["cost_microusd"], auto["input_tokens"]))

    def test_timeout_transport_error_and_overrun_are_recorded(self):
        task = PILOT["pilot_echo"]
        for error, failure in [(subprocess.TimeoutExpired("request", 1), "timeout"), (ProviderError(), "provider")]:
            row = self.evaluate(task, "B", error)
            self.assertEqual(failure, row["failure"])
            self.assertEqual(1, len(row["calls"]))
            self.assertIsNone(row["input_tokens"])
            self.assertIsNone(row["cost_microusd"])
        error = BudgetExceeded(dict(input_tokens=1, output_tokens=9000, cost_microusd=80))
        row = self.evaluate(task, "A", error)
        self.assertEqual(("budget", 9000, 80), (row["failure"], row["output_tokens"], row["cost_microusd"]))
        with patch.dict(execution.LIMITS, max_output_tokens=25):
            row = self.evaluate(task, "C", "invalid")
            self.assertEqual(("budget", 1), (row["failure"], len(row["calls"])))
        with patch.dict(execution.LIMITS, max_calls=1):
            row = self.evaluate(task, "A", "invalid")
            self.assertEqual(("budget", 1), (row["failure"], len(row["calls"])))

    def test_over_budget_output_never_reaches_the_compiler(self):
        task = PILOT["keep_negative"]
        with patch.dict(execution.LIMITS, max_input_tokens=49):
            with patch.object(execution, "compile_program", side_effect=AssertionError("compiled")):
                row = self.evaluate(task, "A", controls.rust(task))
        self.assertEqual(("budget", 50, 7), (row["failure"], row["input_tokens"], row["cost_microusd"]))
        self.assertFalse(row["final"])


class Results(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.log = self.root / "results.json"
        schedule = protocol.schedule
        subset = patch.object(protocol, "schedule", lambda split="heldout": schedule(split)[:1] if split == "pilot"
                              else schedule(split))
        subset.start()
        self.addCleanup(subset.stop)

    def test_resuming_does_not_repeat_a_dispatched_call(self):
        with patch.object(controls, "fixture", return_value=Mock(side_effect=KeyboardInterrupt)):
            with self.assertRaises(KeyboardInterrupt):
                runner.run_schedule(self.root, "pilot")
        with self.assertRaisesRegex(ValueError, "incomplete"):
            runner.load_results(self.log)
        with patch.object(controls, "fixture", side_effect=AssertionError("duplicate")):
            result = runner.run_schedule(self.root, "pilot")
            self.assertEqual("interrupted", result["runs"][0]["failure"])
            self.assertIsNone(result["runs"][0]["output_tokens"])
            self.assertEqual(result, runner.run_schedule(self.root, "pilot"))
        self.assertEqual("control", runner.load_results(self.log)["kind"])

    def test_changed_pins_bad_scores_and_control_pilots_are_rejected(self):
        data = runner.run_schedule(self.root, "pilot")
        self.assertTrue(data["runs"][0]["first"])
        provider = Mock(pins={"model": "test"})
        with self.assertRaisesRegex(ValueError, "pilot settings"):
            runner.run_schedule(self.root / "other", "heldout", provider, self.log)
        provider.assert_not_called()
        data["pins"]["runner_sha256"] = "different"
        self.log.write_text(json.dumps(data))
        with self.assertRaisesRegex(ValueError, "changed settings"):
            runner.run_schedule(self.root, "pilot")
        data["runs"][0]["first"] = False
        self.log.write_text(json.dumps(data))
        with self.assertRaisesRegex(ValueError, "scores"):
            runner.load_results(self.log)
