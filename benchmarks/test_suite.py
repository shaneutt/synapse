"""Quick data, separation, scoring and protocol checks. Native controls live in verify."""

import json
import subprocess
import tempfile
import tomllib
import unittest
from collections import Counter
from dataclasses import replace
from pathlib import Path
from unittest.mock import patch

from . import protocol
from .protocol import Run, Score, schedule, score, select
from .suite import Call, Invocation, rust_prompt, tasks, training_examples, write_hidden, write_project
from .verify import PILOT_ANSWERS, _mismatch


class SuiteTests(unittest.TestCase):
    def test_split_and_clusters(self):
        heldout, pilot = tasks(), tasks("pilot")
        self.assertEqual(Counter(task.family for task in heldout), {"list": 12, "cli": 12, "api": 12})
        self.assertEqual([task.family for task in heldout if task.template], ["list"] * 6)
        self.assertTrue({"list", "cli", "api"} <= {task.family for task in pilot})
        self.assertEqual(len({task.id for task in heldout + pilot}), len(heldout + pilot))
        self.assertTrue({task.cluster for task in heldout}.isdisjoint(task.cluster for task in pilot))
        self.assertFalse(any("filter" in task.intent for task in heldout))
        by_id = {task.id: task for task in heldout}
        for task in heldout:
            if task.edit_of:
                previous = by_id[task.edit_of]
                self.assertEqual((task.cluster, task.family), (previous.cluster, previous.family))
                self.assertNotEqual(previous.intent, task.intent)
            if task.family == "api":
                self.assertGreaterEqual(len(task.apis), 2)
        self.assertEqual(sum(t.family == "api" and bool(t.edit_of) for t in heldout), 6)

    def test_public_descriptions_and_replay_cases(self):
        for task in tasks() + tasks("pilot"):
            with self.subTest(task=task.id), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                self.assertTrue(task.visible and task.hidden)
                self.assertNotEqual(task.mutant, task.reference)
                write_project(root, task)
                entry = root / "src/main.intent"
                self.assertEqual(entry.read_text(encoding="utf-8"), task.intent)
                for case in task.visible:
                    self.assertIn(case.example(), task.intent)
                    self.assertIn(case.example(), task.prose)
                if task.family != "list":
                    self.assertEqual(task.visible, tuple(_cases(root)))
                write_hidden(root, task)
                if task.family == "list":
                    text = entry.read_text(encoding="utf-8")
                    for case in task.hidden:
                        self.assertIn(case.example(), text)
                    for case in task.visible:
                        self.assertNotIn(case.example(), text)
                else:
                    self.assertEqual(tuple(_cases(root)), task.hidden)

    def test_hidden_answers_and_heldout_tasks_stay_out_of_prompts_and_training(self):
        pairs = training_examples()
        self.assertEqual(pairs, tuple((task.intent, task.reference) for task in tasks("pilot")))
        training = "\n".join(text + "".join(outputs) for text, outputs in pairs)
        hidden = " ".join(case.example() for task in tasks("pilot") for case in task.hidden)
        for marker in PILOT_ANSWERS:
            self.assertIn(marker, hidden)
            self.assertNotIn(marker, training)
        for task in tasks():
            self.assertNotIn(task.intent, training)
        all_tasks = tasks() + tasks("pilot")
        hidden_examples = {case.example() for task in all_tasks for case in task.hidden}
        for task in all_tasks:
            sentinel = (Call("private", (372113,), 994431),) if task.family == "list" else (Invocation((), "secret"),)
            altered = replace(task, hidden=sentinel, reference=("private",), mutant=("private",))
            for path in ("A", "B"):
                for diagnostic in (None, "compiler rejected the declared signature", task.visible[0].example()):
                    prompt = rust_prompt(task, path, diagnostic)
                    self.assertEqual(prompt, rust_prompt(altered, path, diagnostic))
                    for marker in PILOT_ANSWERS:
                        self.assertNotIn(marker, prompt)
                    for case in task.visible:
                        self.assertIn(case.example(), prompt)
                    for example in hidden_examples:
                        self.assertNotIn(example, prompt + training)
                    for module, api in task.apis:
                        self.assertIn(f"crate::{module} as {api.rust_signature}", prompt)

    def test_crashes_cannot_validate_a_control_even_with_other_mismatches(self):
        mismatch = "stdout expected one, actual two"
        self.assertTrue(_mismatch(subprocess.CompletedProcess([], 1, "", mismatch)))
        for error in ("expected exit 0, actual 101", "process failed", "timed out"):
            self.assertFalse(_mismatch(subprocess.CompletedProcess([], 1, "", error + ", " + mismatch)))

    def test_schedule_complete_and_rotating(self):
        runs = schedule()
        self.assertEqual(len(runs), 342)
        self.assertEqual(len(set(runs)), len(runs))
        for task in tasks():
            order = []
            for repeat in (1, 2, 3):
                selected = [run for run in runs if run.task_id == task.id and run.repeat == repeat]
                self.assertEqual(set(selected), {Run(task.id, path, repeat) for path in "ABC" + "D" * task.template})
                order.append(selected[0].path)
            self.assertEqual(len(set(order)), 3)
        self.assertTrue(set(runs).isdisjoint(schedule("pilot")))

    def test_hidden_results_can_neither_trigger_nor_select_a_repair(self):
        task = tasks()[0]
        passed = (True,) * len(task.hidden)
        missed = (*passed[:-1], False)
        self.assertEqual(select(True), "first")
        self.assertEqual(select(False, True), "repair")
        self.assertIsNone(select(False, False))
        self.assertEqual(score(task, True, passed), Score(True, True))
        self.assertEqual(score(task, True, missed), Score(False, False))
        self.assertEqual(score(task, False, (), True, passed), Score(False, True))
        self.assertEqual(score(task, False, (), True, missed), Score(False, False))
        self.assertEqual(score(task, False, ()), Score(False, False))
        for args in ((True, ()), (True, passed, True, passed), (False, passed), (True, (1,) * len(passed))):
            with self.assertRaises(ValueError):
                score(task, *args)

    def test_freeze_detects_changed_inputs(self):
        self.assertEqual(len(protocol.verify_freeze()), 64)
        policy = protocol.policy()
        self.assertGreaterEqual(policy["max_calls"], max(len(t.reference) for t in tasks()) + 1)
        frozen = json.loads(protocol.LOCK.read_text(encoding="utf-8"))
        for key in ("schedule", "tasks", "sha256"):
            with patch.object(protocol, "manifest", return_value={**frozen, key: None}):
                with self.assertRaisesRegex(ValueError, "inputs changed"):
                    protocol.verify_freeze()


def _cases(root):
    cases = tomllib.loads((root / "examples.toml").read_text(encoding="utf-8"))["application"]
    return [Invocation(**{**case, "args": tuple(case["args"])}) for case in cases]
