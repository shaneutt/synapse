"""Run every generated program with the same compiler, driver and external oracle."""

import hashlib
import json
import subprocess
import tempfile
import time
import tomllib
from pathlib import Path

from . import sandbox
from .protocol import policy
from .suite import RUST, Call, Task, write_project

LIMITS = policy()
RUSTC = ["rustc", "--edition=2024", "-O", "-C", "overflow-checks=on", "-C", "strip=debuginfo", "-Funsafe-code"]


def digest(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()


def remaining(deadline: float) -> float:
    seconds = deadline - time.monotonic()
    if seconds <= 0:
        raise subprocess.TimeoutExpired("run", LIMITS["timeout_seconds"])
    return seconds


def elapsed(start: float) -> int:
    return round((time.monotonic() - start) * 1000)


def _rust_interface(task: Task) -> str:
    """Force every required function to be public and have the requested type."""
    lines = ["mod candidate;", *(f"mod {module};" for module in task.modules)]
    for function in task.functions:
        name = "run" if function.name == "main" else function.name
        inputs = ", ".join(RUST[ty] for _, ty in function.params)
        lines.extend([
            f"pub use candidate::{name};",
            f"const _: fn({inputs}) -> {RUST[function.output]} = {name};",
        ])
    return "\n".join(lines) + "\n"


def _list_driver(task: Task, direct: bool) -> str:
    function = task.functions[-1].name
    call = f'println!("{{:?}}", {function}(xs));' if direct else (
        "let input = xs.into_iter().rev().fold(List::Nil, |tail, x| List::Cons(x, Box::new(tail)));\n"
        f'println!("{{}}", {function}(input));'
    )
    return (
        "fn main() {\n"
        "    let xs: Vec<i64> = std::env::args().skip(1).map(|x| x.parse().unwrap()).collect();\n"
        f"    {call}\n}}\n"
    )


def _unfence(source: str) -> str:
    text = source.strip()
    fence = "```"
    if text.startswith(fence) and text.endswith("\n" + fence):
        return text.partition("\n")[2].rsplit("\n", 1)[0].strip()
    return text


def sources(task: Task, direct: bool, code: str, deadline: float) -> dict[str, str]:
    """Use only trusted declarations to generate API definitions and argument parsing."""
    files = {}
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        write_project(root, task)

        def adapter(mode, path):
            result = sandbox.run(["/tools/benchmark", mode, path], root, timeout=remaining(deadline))
            if result.returncode:
                raise RuntimeError(f"failed to emit trusted {mode}")
            return result.stdout

        for module in task.modules:
            files[f"{module}.rs"] = adapter("module", f"src/{module}.synapse")
        if direct:
            files["candidate.rs"] = _unfence(code)
            code = _rust_interface(task)
            if task.family != "list":
                code += "use run as synapse_main;\n" + adapter("wrapper", ".")
        if task.family == "list":
            code += "\n" + _list_driver(task, direct)
        files["main.rs"] = code
        return files


def compile_program(root: Path, files: dict[str, str], deadline: float) -> str | None:
    for name, source in files.items():
        (root / name).write_text(source, encoding="utf-8")
    result = sandbox.run(
        [*RUSTC, "main.rs", "-o", "candidate"], root, writable=True, timeout=remaining(deadline)
    )
    if result.returncode:
        return "Compiler error: " + result.stderr[:2048]
    return None


def _case(root: Path, case, deadline: float) -> str | None:
    if isinstance(case, Call):
        args, env = map(str, case.xs), {}
        expected = (0, json.dumps(case.expected) + "\n", "")
    else:
        args, env = case.args, case.env
        expected = case.status, case.stdout, case.stderr
    try:
        timeout = min(remaining(deadline), LIMITS["case_seconds"])
        result = sandbox.run(["./candidate", *args], root, timeout=timeout, env=env)
        if time.monotonic() > deadline:
            return "timeout"
    except subprocess.TimeoutExpired:
        return "timeout"
    except UnicodeDecodeError:
        return "encoding"
    if result.returncode < 0 or result.returncode > 1:
        return "crash"
    if (result.returncode, result.stdout, result.stderr) != expected:
        return "mismatch"
    return None


def cases(root: Path, examples: tuple, deadline: float) -> list[str | None]:
    return [_case(root, case, deadline) for case in examples]


def _expand(task: Task, auto: bool, replies: list[str], deadline: float):
    """The offline helper exports the next unanswered prompt and never calls a model."""
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        write_project(root, task)
        command = ["/tools/compare", "auto" if auto else "model"]
        for index, text in enumerate(replies):
            name = f"reply-{index}"
            (root / name).write_text(text, encoding="utf-8")
            command.append(name)
        result = sandbox.run(command, root, writable=True, timeout=remaining(deadline))
        trace = root / "trace.toml"
        if not trace.exists():
            return [], None, None, "Axon failed to produce a trace"
        attempts = tomllib.loads(trace.read_text(encoding="utf-8"))["attempts"]
        for attempt in attempts:
            del attempt["elapsed_us"]  # This measures reading the fixture, not inference.
        request = root / "request"
        prompt = request.read_bytes().decode() if request.exists() else None
        return attempts, prompt, None if result.returncode else result.stdout, result.stderr[:2048]


def matches_calls(trace: list[dict], calls: list[dict]) -> bool:
    """A timeout or interrupted correction can leave the offline trace incomplete."""
    return bool(trace) and len(trace) == len(calls) and all(
        attempt["route"] == "provider"
        and attempt["input_sha256"] == call["input_sha256"]
        and attempt.get("output_sha256") == call.get("output_sha256")
        and attempt.get("repair") == call["repair"]
        for attempt, call in zip(trace, calls)
    )


class Expansion:
    """Keep one fresh sequence of calls, including any compiler or example correction."""

    def __init__(self, task: Task, auto: bool):
        self.task, self.auto = task, auto
        self.replies = []
        self.prompts = []
        self.snapshots = []
        self.correction = None
        self.auto_trace = []

    def generate(self, ask, deadline: float, diagnostic: tuple[str, str] | None):
        if diagnostic is not None:
            # As in Intent's pipeline repair, replace only the first generated step.
            kind, reason = diagnostic
            prompt = self.prompts[0] + "\n\nREPAIR\n" + reason + "\nReturn complete corrected Synapse source only."
            self.correction = dict(input_sha256=digest(prompt), repair=kind, attempt=2)
            self.replies[0] = ask(prompt, kind)
        self.snapshots.append(None)
        while True:
            trace, prompt, code, error = _expand(self.task, self.auto, self.replies, deadline)
            self.snapshots[-1] = (self.replies.copy(), trace)
            providers = [entry for entry in trace if entry["route"] == "provider"]
            for index, reply in enumerate(self.replies):
                if index >= len(providers) or providers[index].get("output_sha256") != digest(reply):
                    return None, error
                if providers[index]["input_sha256"] != digest(self.prompts[index]):
                    raise RuntimeError("Axon prompt changed within an expansion")
            if prompt is None or diagnostic is not None:
                return code, error
            if not providers or providers[-1]["input_sha256"] != digest(prompt):
                raise RuntimeError("Axon trace does not match exported prompt")
            self.prompts.append(prompt)
            self.replies.append(ask(prompt, providers[-1].get("repair")))

    def trace(self, snapshots=None) -> list[dict]:
        """Export one entry per route, without counting fixture reconstruction."""
        if snapshots is None:
            snapshots = self.snapshots
        if not snapshots or not snapshots[0]:
            return []
        attempts = snapshots[0][1].copy()
        if self.correction and len(snapshots) == 2 and snapshots[1]:
            # The expander validates a replacement in the original slot. Record
            # the actual repair request sent by the runner, once.
            entry = next((a for a in snapshots[1][1] if a["route"] == "provider"), None)
            if entry:
                attempts.append({**entry, **self.correction})
        return attempts

    def matches_auto(self) -> bool:
        """Only identical real prompt, response and routing traces justify D reuse."""
        if self.auto or self.task.template or not self.snapshots:
            return False
        deadline = time.monotonic() + LIMITS["timeout_seconds"]
        checks = []
        for snapshot in self.snapshots:
            if not snapshot or not snapshot[1]:
                return False
            replies, trace = snapshot
            other, _, _, _ = _expand(self.task, True, replies, deadline)
            checks.append((replies, other))
            if other != trace:
                return False
        self.auto_trace = self.trace(checks)
        return True
