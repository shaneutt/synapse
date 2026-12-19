"""Use a loopback stand-in and synthetic outcomes only. No model weights or external services."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from . import local, protocol, runner
from .suite import tasks
from .test_analyze import _fixture, _miss, _usage
from .transport import BudgetExceeded, ProviderError

SERVER = '''#!/usr/bin/python3
import json, os, socket, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

args = dict(zip(sys.argv[1:-1:2], sys.argv[2:-1:2]))
assert args["--n-gpu-layers"] == "0" and args["--parallel"] == "1"
assert sys.argv[-1] == "--no-context-shift"
assert {name for _, name in socket.if_nameindex()} == {"lo"}
assert "PRIVATE_MARKER" not in os.environ and not Path("/home").exists()
model = Path(args["--model"])
assert not os.access(model, os.W_OK)
text = model.read_text()

class Handler(BaseHTTPRequestHandler):
    def reply(self, code, body):
        self.send_response(code)
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        assert self.path == "/health"
        if not self.server.ready:
            self.server.ready = True
            self.reply(503, {"error": "loading"})
        else:
            self.reply(200, {"status": "ok"})

    def do_POST(self):
        assert self.path == "/v1/chat/completions"
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert body["model"] == args["--alias"] == "synthetic"
        assert not body["stream"] and body["messages"][-1]["role"] == "user"
        assert body["max_tokens"] == 8192 and body["messages"][-1]["content"]
        self.reply(200, {"model": "other" if text == "drift" else body["model"],
                         "choices": [{"message": {"content": text}}],
                         "usage": {"prompt_tokens": 6, "completion_tokens": 4}})

server = HTTPServer((args["--host"], int(args["--port"])), Handler)
server.ready = False
server.serve_forever()
'''


class Adapter(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.root = Path(root.name)
        self.server = self.root / "server"
        self.server.write_text(SERVER)
        self.server.chmod(0o700)
        self.weights = self.root / "stand-in.gguf"

    def adapter(self, content):
        self.weights.write_text(content)
        return local.provider(self.server, self.weights, "synthetic")

    def test_isolated_candidate_records_usage_and_resource_samples(self):
        adapter = self.adapter("public fixture")
        candidate = runner.Candidate(self.root, adapter, lambda _: None)
        with patch.dict(os.environ, {"PRIVATE_MARKER": "private"}):
            self.assertEqual("public fixture", candidate.ask("public request", None))
        call, = candidate.calls
        self.assertEqual((6, 4, None), (call["input_tokens"], call["output_tokens"], call["cost_microusd"]))
        self.assertGreater(call["peak_rss_kib"], 0)
        self.assertGreaterEqual(call["latency_ms"], call["startup_ms"])
        self.assertGreater(adapter.pins["local"]["hardware"]["ram_kib"], 0)

    def test_isolated_standin_uses_real_compiler_scoring_and_replay(self):
        task = next(t for t in tasks("pilot") if t.id == "keep_negative")
        adapter = self.adapter(task.reference[0])
        row = runner.evaluate(self.root, task, protocol.Run(task.id, "C", 1), adapter)
        self.assertTrue(row["first"] and row["replay_passed"], row["failure"])

    def test_gguf_and_server_are_pinned_and_token_overruns_and_identity_drift_fail(self):
        settings = dict(timeout=5, max_input_tokens=5, max_output_tokens=8192)
        first = self.adapter("ok")
        with self.assertRaises(BudgetExceeded):
            first("public", **settings)
        second = self.adapter("drift")
        self.assertNotEqual(first.pins, second.pins)
        with self.assertRaises(ProviderError):
            second("public", **settings)
        self.server.write_text("#!/bin/sh\nexit 1\n")
        broken = self.adapter("drift")
        self.assertNotEqual(second.pins, broken.pins)
        with self.assertRaises(ProviderError):
            broken("public", **settings)


class Comparison(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.hosted, self.local = (Path(root.name) / name for name in ("hosted.json", "local.json"))
        hosted, self.data = _fixture(), _fixture()
        for study in (hosted, self.data):
            study["pins"].update(python="test", rustc="test", bubblewrap="test", binaries_sha256={"test": "a" * 64})
        templates = {task.id for task in tasks() if task.template}
        for row in hosted["runs"]:
            if row["task_id"] in templates and row["path"] != "D":
                _miss(row)
        self.hosted.write_text(json.dumps(hosted))
        self.limits = dict(min_final_rate=1, max_mean_latency_ms=100, max_startup_ms=20, max_peak_rss_kib=300)
        self.data["pins"].update(model="synthetic-local", provider_sha256="8" * 64,
                                 local=dict(backend=local.BACKEND, hardware={"cpu": "test"}, limits=self.limits))
        for row in self.data["runs"]:
            if row["calls"]:
                _usage(row, cost_microusd=None, startup_ms=20, peak_rss_kib=300, latency_ms=50)
        self.row = next(row for row in self.data["runs"] if row["reuse_d"])

    def compare(self):
        self.local.write_text(json.dumps(self.data))
        return local.compare(self.hosted, self.local)

    def test_preferred_d_counts_verified_reuse_and_no_call_templates(self):
        result = self.compare()
        self.assertEqual("D", result["preferred_path"])
        self.assertEqual(108, result["local"]["runs"])
        self.assertEqual(90, result["local_metrics"]["measured_calls"])
        self.assertEqual(20, result["local_metrics"]["mean_startup_ms"])
        self.assertIsNone(result["local"]["microusd_per_correct"])
        self.assertTrue(result["meets_local_limits"])
        _miss(self.row)
        result = self.compare()
        self.assertAlmostEqual(-1 / 108, result["local_minus_hosted"]["gain"])
        self.assertEqual({"hidden mismatch": 1}, result["local"]["final_failures"])
        self.assertFalse(result["meets_local_limits"])
        self.row["reuse_d"] = False
        with self.assertRaises(ValueError):
            self.compare()

    def test_unknown_measurements_or_absent_limits_preclude_acceptance(self):
        self.data["pins"]["local"]["limits"] = None
        self.assertIsNone(self.compare()["meets_local_limits"])
        self.data["pins"]["local"]["limits"] = self.limits
        _usage(self.row, startup_ms=None)
        self.assertIsNone(self.compare()["meets_local_limits"])
        _usage(self.row, startup_ms=21)
        self.assertFalse(self.compare()["meets_local_limits"])
        _usage(self.row, startup_ms=-1)
        with self.assertRaises(ValueError):
            self.compare()
        for bad in ({"max_startup_ms": 1}, dict(self.limits, min_final_rate=True),
                    dict(self.limits, max_peak_rss_kib=float("inf"))):
            with self.assertRaises(ValueError):
                local._limits(bad)

    def test_rejects_different_toolchains_controls_pilots_and_deferred_paths(self):
        self.data["pins"]["rustc"] = "different"
        with self.assertRaisesRegex(ValueError, "toolchain"):
            self.compare()
        self.local.write_text(self.hosted.read_text())
        with self.assertRaisesRegex(ValueError, "local measurement"):
            local.compare(self.hosted, self.local)
        control = _fixture()
        control.update(kind="control", pins={"model": "offline-controls"})
        for invalid in (control, _fixture("pilot"), _fixture()):
            self.hosted.write_text(json.dumps(invalid))
            with self.assertRaisesRegex(ValueError, "preferred path"):
                local.compare(self.hosted, self.local)

    def test_cli_compares_without_inference_and_requires_explicit_live_opt_in(self):
        expected = self.compare()
        command = [sys.executable, "-B", "-m", "benchmarks.local"]
        result = subprocess.check_output([*command, "compare", self.hosted, self.local])
        self.assertEqual(expected, json.loads(result))
        rejected = subprocess.run([*command, "run", self.local, "--split", "pilot", "--model", "demo",
                                   "--server", "missing", "--gguf", "missing"], capture_output=True)
        self.assertNotEqual(0, rejected.returncode)
        self.assertIn(b"--live", rejected.stderr)
