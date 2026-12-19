"""One fresh, trusted provider process per request. Candidate code runs elsewhere."""

import hashlib
import json
import math
import os
import shutil
import signal
import subprocess
import tempfile
from pathlib import Path


class ProviderError(Exception):
    """Provider unavailable, identity drift or incomplete accounting. Stop the run."""


class BudgetExceeded(Exception):
    """A response exceeded this run's remaining tokens."""

    def __init__(self, response: dict):
        super().__init__("provider exceeded the remaining token allowance")
        self.response = response


def _checksum(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


class CommandProvider:
    """Exchange one UTF-8 JSON request and response with a user-selected adapter."""

    def __init__(self, command: list[str], model: str):
        executable = shutil.which(command[0]) if command else None
        if not executable or not model.strip():
            raise ProviderError("specify an installed provider command and an exact model")
        self.command = [os.path.abspath(executable), *command[1:]]
        files = []
        for i, value in enumerate(self.command):
            if value and not value.startswith("-") and Path(value).is_file():
                path = Path(value).absolute()
                self.command[i] = str(path)
                files.append(_checksum(path))
        # Arguments might include private locations. Record only a digest.
        self.model = model
        self.pins = {
            "model": model,
            "provider_sha256": hashlib.sha256(json.dumps([self.command, files]).encode()).hexdigest(),
        }

    def __call__(
        self, prompt: str, *, timeout: float, max_input_tokens: int, max_output_tokens: int
    ) -> dict:
        if not math.isfinite(timeout) or timeout <= 0:
            raise subprocess.TimeoutExpired("provider", timeout)
        if min(max_input_tokens, max_output_tokens) <= 0:
            raise BudgetExceeded({})
        request = json.dumps({
            "model": self.model,
            "prompt": prompt,
            "max_input_tokens": max_input_tokens,
            "max_output_tokens": max_output_tokens,
        }).encode()
        with tempfile.TemporaryDirectory() as root, tempfile.TemporaryFile() as output:
            try:
                with subprocess.Popen(
                    self.command, cwd=root, start_new_session=True, stdin=subprocess.PIPE,
                    stdout=output, stderr=subprocess.DEVNULL,
                ) as child:
                    try:
                        child.communicate(request, timeout=timeout)
                    except (subprocess.TimeoutExpired, KeyboardInterrupt) as cause:
                        try:
                            os.killpg(child.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                        if isinstance(cause, KeyboardInterrupt):
                            raise
                        raise subprocess.TimeoutExpired("provider", timeout) from None
            except OSError as exc:
                raise ProviderError("could not start the provider adapter") from exc
            if child.returncode:
                raise ProviderError(f"provider adapter exited with status {child.returncode}")
            if output.tell() > 1048576:
                raise ProviderError("provider response exceeds one MiB")
            output.seek(0)
            try:
                data = json.load(output)
            except (UnicodeError, ValueError) as exc:
                raise ProviderError("provider returned invalid JSON") from exc
        if not isinstance(data, dict) or data.get("model") != self.model or not isinstance(data.get("text"), str):
            raise ProviderError("missing model output or unexpected model")
        try:
            data["text"].encode("utf-8")
        except UnicodeError as exc:
            raise ProviderError("model output is not valid UTF-8") from exc
        for field in ("input_tokens", "output_tokens", "cost_microusd"):
            value = data.get(field)
            if field == "cost_microusd" and value is None:
                continue
            if type(value) is not int or value < 0:
                raise ProviderError(f"missing or invalid {field}")
        data.setdefault("cost_microusd", None)
        if data["input_tokens"] > max_input_tokens or data["output_tokens"] > max_output_tokens:
            raise BudgetExceeded(data)
        return data
