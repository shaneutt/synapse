"""Offline checks for the measurement boundary. No live model or secrets."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from . import sandbox
from .transport import BudgetExceeded, CommandProvider, ProviderError


class TransportTests(unittest.TestCase):
    def request(self, provider, **overrides):
        options = {"max_input_tokens": 128, "max_output_tokens": 20, "timeout": 5}
        return provider("public example", **{**options, **overrides})

    def test_incomplete_usage_identity_drift_or_transport_error_stops_run(self):
        for answer in (
            {"model": "demo", "text": "\ud800", "input_tokens": 1, "output_tokens": 1},
            {"model": "other", "text": "code", "input_tokens": 1, "output_tokens": 1},
            {"model": "demo", "text": "code", "output_tokens": 1},
            {"model": "demo", "input_tokens": 0, "output_tokens": 1},
            {"model": "demo", "text": "code", "input_tokens": False, "output_tokens": 1},
        ):
            cmd = [sys.executable, "-I", "-c", f"print({json.dumps(answer)!r})"]
            with self.assertRaises(ProviderError):
                self.request(CommandProvider(cmd, "demo"))
        with self.assertRaisesRegex(ProviderError, "status 7"):
            self.request(CommandProvider([sys.executable, "-c", "exit(7)"], "demo"))
        with self.assertRaises(subprocess.TimeoutExpired):
            self.request(CommandProvider([sys.executable, "-c", "import time; time.sleep(10)"], "demo"), timeout=0.1)

    def test_interrupt_stops_the_provider_process_group(self):
        provider = CommandProvider([sys.executable, "-c", "import time; time.sleep(10)"], "demo")
        with patch.object(subprocess.Popen, "communicate", side_effect=KeyboardInterrupt):
            with patch.object(os, "killpg", wraps=os.killpg) as stop:
                with self.assertRaises(KeyboardInterrupt):
                    self.request(provider)
                stop.assert_called_once()

    def test_claude_adapter_counts_cache_and_preserves_unknown_cost(self):
        with tempfile.TemporaryDirectory() as directory:
            command = Path(directory) / "provider"
            command.write_text(
                "#!/usr/bin/env python3\n"
                "import json, os, sys\n"
                "assert sys.stdin.read() == 'public example'\n"
                "assert os.environ['CLAUDE_CODE_MAX_OUTPUT_TOKENS'] == '20'\n"
                "assert '--no-session-persistence' in sys.argv and '--safe-mode' in sys.argv\n"
                "assert sys.argv[sys.argv.index('--tools') + 1] == ''\n"
                "print(json.dumps({'result': 'code', 'is_error': False, 'modelUsage': {'demo': {}}, "
                "'usage': {'input_tokens': 3, 'cache_creation_input_tokens': 5, 'cache_read_input_tokens': 8, "
                "'output_tokens': 7}}))\n", encoding="utf-8",
            )
            command.chmod(0o700)
            args = [sys.executable, "-I", str(Path(__file__).with_name("claude.py")), str(command)]
            adapter = CommandProvider(args, "demo")
            result = self.request(adapter)
            self.assertEqual((16, 7, None), (result["input_tokens"], result["output_tokens"], result["cost_microusd"]))
            with self.assertRaises(BudgetExceeded) as rejected:
                self.request(adapter, max_input_tokens=15)
            self.assertEqual(result, rejected.exception.response)
            command.write_text("#!/bin/sh\nexit 7\n", encoding="utf-8")
            self.assertNotEqual(adapter.pins, CommandProvider(args, "demo").pins)


class IsolationTests(unittest.TestCase):
    def test_private_mount_environment_and_exact_streams(self):
        with tempfile.TemporaryDirectory() as directory, patch.dict(os.environ, {"PRIVATE_MARKER": "unavailable"}):
            root = Path(directory)
            check = (
                "from pathlib import Path; import os; "
                "assert 'PRIVATE_MARKER' not in os.environ; assert os.environ['DEMO'] == 'ok'; "
                "assert not Path('/home').exists(); assert Path.cwd() == Path('/work'); "
                "assert not os.access('.', os.W_OK); print('done', end='\\r\\n')"
            )
            result = sandbox.run(["/usr/bin/python3", "-I", "-c", check], root, timeout=5, env={"DEMO": "ok"})
            self.assertEqual(0, result.returncode, result.stderr)
            self.assertEqual("done\r\n", result.stdout)
            # Candidate output cannot identify a sandbox setup failure.
            failed = sandbox.run(["/usr/bin/python3", "-I", "-c",
                                  "import sys; sys.exit('bwrap: simulated failure')"], root, timeout=5)
            self.assertEqual((failed.returncode, failed.stderr), (1, "bwrap: simulated failure\n"))
            with self.assertRaises(subprocess.TimeoutExpired):
                sandbox.run(["/usr/bin/sleep", "10"], root, timeout=0.1)
            with self.assertRaises(ValueError):
                sandbox.run(["./candidate"], root, writable=True, timeout=5)
            for source in (sandbox.ROOT, sandbox.ROOT.parent, Path(__file__).parent):
                with self.assertRaises(ValueError):
                    sandbox.run(["/usr/bin/true"], source, timeout=5)
