"""Run the frozen comparison or its explicitly labelled offline controls."""

import argparse
import fcntl
import hashlib
import json
import os
import platform
import subprocess
import tempfile
import time
from dataclasses import asdict
from pathlib import Path

from . import controls, execution, protocol, sandbox
from .execution import LIMITS, digest, elapsed, remaining
from .suite import Task, rust_prompt, tasks
from .transport import BudgetExceeded, CommandProvider, ProviderError

USAGE = ("input_tokens", "output_tokens", "cost_microusd")
TRANSPORT_METRICS = (*USAGE, "startup_ms", "peak_rss_kib")


def _usage(calls: list[dict]) -> dict:
    totals = {}
    for key in USAGE:
        values = [call.get(key) for call in calls]
        totals[key] = None if None in values else sum(values)
    return totals


def _save(root: Path, name: str, text: str) -> None:
    """Publish a complete file on the same volume, including when resuming."""
    with tempfile.NamedTemporaryFile(dir=root, mode="w", encoding="utf-8", delete=False) as output:
        output.write(text)
        output.flush()
        os.fsync(output.fileno())
    os.replace(output.name, root / name)


def _store(root: Path, text: str) -> str:
    key = digest(text)
    if (root / key).exists():
        _read(root, key)
    else:
        _save(root, key, text)
    return key


def _read(root: Path, key: str) -> str:
    if len(key) != 64 or any(c not in "0123456789abcdef" for c in key):
        raise ValueError("invalid artifact digest")
    data = (root / key).read_bytes().decode()
    if digest(data) != key:
        raise ValueError("artifact digest changed")
    return data


class Candidate:
    """One clock and one allowance, across declarations, diagnostics and retests."""

    def __init__(self, root: Path, provider, checkpoint):
        self.root, self.provider, self.checkpoint = root, provider, checkpoint
        self.calls = []
        self.started = time.monotonic()
        self.deadline = self.started + LIMITS["timeout_seconds"]

    @property
    def repaired(self):
        return any(call["repair"] for call in self.calls)

    def ask(self, prompt: str, repair: str | None) -> str:
        usage = _usage(self.calls)
        inputs = LIMITS["max_input_tokens"] - usage["input_tokens"]
        outputs = LIMITS["max_output_tokens"] - usage["output_tokens"]
        if len(self.calls) >= LIMITS["max_calls"] or min(inputs, outputs) <= 0 or (repair and self.repaired):
            raise BudgetExceeded({})
        remaining(self.deadline)
        call = dict(repair=repair, input_sha256=digest(prompt), latency_ms=None, **dict.fromkeys(USAGE))
        self.calls.append(call)
        self.checkpoint(self)
        started = time.monotonic()
        try:
            result = self.provider(
                prompt, timeout=remaining(self.deadline), max_input_tokens=inputs, max_output_tokens=outputs
            )
        except BudgetExceeded as error:
            call.update({key: error.response.get(key) for key in USAGE})
            if "text" in error.response:
                call["output_sha256"] = _store(self.root, error.response["text"])
            raise
        finally:
            call["latency_ms"] = elapsed(started)
        for key in TRANSPORT_METRICS:
            if key in result:
                value = result[key]
                if value is not None and (type(value) is not int or value < 0):
                    raise ProviderError(f"invalid {key}")
                call[key] = value
        call["output_sha256"] = _store(self.root, result["text"])
        if call["input_tokens"] is None or call["output_tokens"] is None:
            raise ProviderError("missing token counts")
        if call["input_tokens"] > inputs or call["output_tokens"] > outputs:
            raise BudgetExceeded(result)
        remaining(self.deadline)
        return result["text"]


def _empty(run: protocol.Run) -> dict:
    return dict(
        **asdict(run), first=False, final=False, first_visible=False, repair_visible=None,
        hidden=[], hidden_failures=[], first_failure=None, failure="interrupted", repaired=False,
        calls=[], trace=[], auto_trace=[], reuse_d=False,
        latency_ms=0, replay_ms=None, replay_passed=None, replay_matched=None, sources={},
        **dict.fromkeys(USAGE),
    )


def _replay(root: Path, task: Task, row: dict):
    """Recompile exactly the selected Rust files and repeat the checks without generation."""
    started = time.monotonic()
    deadline = started + LIMITS["timeout_seconds"]
    files = {name: _read(root, key) for name, key in row["sources"].items()}
    row.update(replay_passed=False, replay_matched=False)
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        try:
            if not execution.compile_program(work, files, deadline):
                visible = execution.cases(work, task.visible, deadline)
                hidden = execution.cases(work, task.hidden, deadline)
                row["replay_passed"] = not any(visible + hidden)
                row["replay_matched"] = not any(visible) and hidden == row["hidden_failures"]
        except subprocess.TimeoutExpired:
            pass
    row["replay_ms"] = elapsed(started)


def _attempt(task: Task, path: str, candidate: Candidate, expansion, diagnostic):
    if diagnostic and diagnostic[0] != "compiler":
        diagnostic = ("example", diagnostic[1])
    if expansion is None:
        repair = None if diagnostic is None else diagnostic[0]
        prompt = rust_prompt(task, path, diagnostic[1] if diagnostic else None)
        code = candidate.ask(prompt, repair)
    else:
        code, error = expansion.generate(candidate.ask, candidate.deadline, diagnostic)
        if code is None:
            return None, ("compiler", error)
    files = execution.sources(task, expansion is None, code, candidate.deadline)
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        error = execution.compile_program(work, files, candidate.deadline)
        if error:
            return None, ("compiler", error)
        failures = execution.cases(work, task.visible, candidate.deadline)
        for case, reason in zip(task.visible, failures):
            if reason:
                return None, (reason, f"Public example failed ({reason}): {case.example()}")
        # Selection is final. No path back to the provider from here.
        return (files, execution.cases(work, task.hidden, candidate.deadline)), None


def evaluate(root: Path, task: Task, run: protocol.Run, provider, checkpoint=lambda candidate: None) -> dict:
    row = _empty(run)
    candidate = Candidate(root, provider, checkpoint)
    expansion = execution.Expansion(task, run.path == "D") if run.path in "CD" else None
    diagnostic = None
    selected = None
    try:
        while True:
            selected, diagnostic = _attempt(task, run.path, candidate, expansion, diagnostic)
            if diagnostic and not candidate.repaired:
                row["first_failure"] = diagnostic[0]
            if selected or candidate.repaired or not candidate.calls:
                break
        if selected:
            files, hidden = selected
            row.update(hidden=[reason is None for reason in hidden], hidden_failures=hidden)
            row["failure"] = next((reason for reason in hidden if reason), None)
            row["sources"] = {name: _store(root, source) for name, source in files.items()}
        else:
            row["failure"] = diagnostic[0]
    except subprocess.TimeoutExpired:
        row["failure"] = "timeout"
    except BudgetExceeded:
        row["failure"] = "budget"
    except ProviderError:
        row["failure"] = "provider"
    row.update(
        calls=candidate.calls, **_usage(candidate.calls), latency_ms=elapsed(candidate.started),
        repaired=candidate.repaired, first_visible=bool(selected) and not candidate.repaired,
        repair_visible=bool(selected) if candidate.repaired else None,
    )
    if not row["first_failure"]:
        row["first_failure"] = "compiler" if candidate.repaired else row["failure"]
    row.update(asdict(_score(task, row)))
    if expansion:
        row["trace"] = expansion.trace()
        try:
            row["reuse_d"] = execution.matches_calls(row["trace"], candidate.calls) and expansion.matches_auto()
            row["auto_trace"] = expansion.auto_trace
        except subprocess.TimeoutExpired:
            row["reuse_d"] = False
    if selected:
        _replay(root, task, row)
    return row


def _score(task, row):
    verdicts = tuple(row["hidden"])
    first = row["first_visible"]
    return protocol.score(task, first, verdicts if first else (), row["repair_visible"], () if first else verdicts)


def _pins(provider):
    files = [protocol.ROOT / "axon/examples/compare.rs"]
    files.extend(protocol.HERE / f"{name}.py" for name in ("runner", "controls", "execution", "sandbox", "transport"))
    runner = hashlib.sha256(b"".join(path.read_bytes() for path in files)).hexdigest()
    model = provider.pins if provider else {"model": "offline-controls"}
    return {**model, **sandbox.pins(), "python": platform.python_version(), "runner_sha256": runner}


def load_results(path: Path, *, partial=False) -> dict:
    """Reject incomplete, out-of-order, stale or internally inconsistent evidence."""
    data = json.loads(path.read_bytes())
    if data["schema"] != 1 or data["kind"] not in ("measurement", "control"):
        raise ValueError("unrecognized results")
    if (data["kind"] == "control") != (data["pins"]["model"] == "offline-controls"):
        raise ValueError("invalid control label")
    if data["kind"] == "measurement" and "provider_sha256" not in data["pins"]:
        raise ValueError("missing provider fingerprint")
    if data["freeze"] != protocol.verify_freeze():
        raise ValueError("different frozen inputs")
    suite = {task.id: task for task in tasks(data["split"])}
    schedule = protocol.schedule(data["split"])
    rows = data["runs"]
    if len(rows) > len(schedule) or (not partial and len(rows) != len(schedule)):
        raise ValueError("incomplete or extra runs")
    for run, row in zip(schedule, rows):
        task = suite[run.task_id]
        fields = {**asdict(run), **asdict(_score(task, row)), **_usage(row["calls"])}
        if any(type(row[key]) is not type(value) or value != row[key] for key, value in fields.items()):
            raise ValueError("run identity, scores or usage disagree")
        if row["hidden"] != [reason is None for reason in row["hidden_failures"]]:
            raise ValueError("hidden verdicts disagree")
        repaired = [call for call in row["calls"] if call["repair"]]
        if len(row["calls"]) > LIMITS["max_calls"] or len(repaired) > 1 or row["repaired"] != bool(repaired):
            raise ValueError("invalid call or repair count")
        if row["reuse_d"] and (
            run.path != "C" or task.template or row["trace"] != row["auto_trace"]
            or not execution.matches_calls(row["trace"], row["calls"])
        ):
            raise ValueError("invalid D reuse")
    return data


def _run(root: Path, split: str, provider, pilot: Path | None) -> dict:
    pins = _pins(provider)
    settings = dict(schema=1, kind="measurement" if provider else "control",
                    split=split, freeze=protocol.verify_freeze(), pins=pins)
    if provider and pins["model"] == "offline-controls":
        raise ValueError("reserved control identifier")
    if provider and split == "heldout":
        if not pilot:
            raise ValueError("supply a completed measurement pilot using --pilot")
        trial = load_results(pilot)
        if trial["split"] != "pilot" or trial["kind"] != "measurement" or trial["pins"] != pins:
            raise ValueError("pilot settings differ")
        if any(row["failure"] in ("interrupted", "provider", "budget", "timeout") for row in trial["runs"]):
            raise ValueError("calibrate the budgets and check the provider on the pilot first")
        if not any(
            row["task_id"] == "pilot_pipeline" and row["path"] == "C" and row["hidden"] for row in trial["runs"]
        ):
            raise ValueError("the pilot needs a complete multi-capability program")
        settings["pilot_sha256"] = hashlib.sha256(pilot.read_bytes()).hexdigest()

    path = root / "results.json"
    if path.exists():
        data = load_results(path, partial=True)
        if {k: v for k, v in data.items() if k != "runs"} != settings:
            raise ValueError("cannot resume with changed settings")
        for row in data["runs"]:
            for key in row["sources"].values():
                _read(root, key)
            for call in row["calls"]:
                if "output_sha256" in call:
                    _read(root, call["output_sha256"])
    else:
        if any(root.iterdir()):
            raise ValueError("start in an empty directory")
        data = dict(**settings, runs=[])
        _save(root, path.name, json.dumps(data))
    suite = {task.id: task for task in tasks(split)}
    runs = data["runs"]
    schedule = protocol.schedule(split)
    pending = root / "pending.json"
    if pending.exists() and runs:
        previous = json.loads(pending.read_bytes())
        if all(previous[k] == v for k, v in asdict(schedule[len(runs) - 1]).items()):
            pending.unlink()
    for run in schedule[len(runs):]:
        task = suite[run.task_id]

        def checkpoint(candidate):
            # Reserve each call before dispatch. A crash cannot silently buy a retry.
            row = _empty(run)
            row.update(calls=candidate.calls, repaired=candidate.repaired,
                       latency_ms=elapsed(candidate.started), **_usage(candidate.calls))
            _save(root, pending.name, json.dumps(row))

        if pending.exists():
            row = json.loads(pending.read_bytes())
            if any(row[k] != v for k, v in asdict(run).items()):
                raise ValueError("pending run disagrees with the schedule")
        else:
            row = evaluate(root, task, run, provider or controls.fixture(task, run.path), checkpoint)
        runs.append(row)
        _save(root, path.name, json.dumps(data))
        pending.unlink(missing_ok=True)
        print(f"{len(runs)}/{len(schedule)} {run.task_id} {run.path} {row['failure'] or 'passed'}", flush=True)
        if row["failure"] == "provider":
            raise ProviderError("provider failure saved, check the adapter before resuming")
    return data


def run_schedule(directory: Path, split: str, provider=None, pilot: Path | None = None) -> dict:
    root = directory.resolve()
    if root.is_relative_to(protocol.ROOT):
        raise ValueError("store results privately outside the repository")
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    if root.stat().st_mode & 0o077 or root.stat().st_uid != os.getuid():
        raise ValueError("use a private directory owned by the current user")
    lock = os.open(root, os.O_DIRECTORY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return _run(root, split, provider, pilot)
    finally:
        os.close(lock)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--control", action="store_true", help="offline fixtures only")
    mode.add_argument("--live", action="store_true", help="explicitly enable model calls and possible charges")
    parser.add_argument("--split", required=True, choices=("pilot", "heldout"))
    parser.add_argument("--pilot", type=Path, help="pilot results.json for live heldout runs")
    parser.add_argument("--model", help="exact provider model ID")
    parser.add_argument("directory", type=Path, help="private output directory")
    parser.add_argument("--provider", nargs=argparse.REMAINDER, help="trusted adapter command, last option")
    args = parser.parse_args()
    if args.control and (args.provider or args.model or args.pilot):
        parser.error("controls cannot use a model or pilot")
    if args.live and not (args.model and args.provider):
        parser.error("--live requires --model and --provider")
    provider = CommandProvider(args.provider, args.model) if args.live else None
    result = run_schedule(args.directory, args.split, provider, args.pilot)
    if args.control:
        templates = {task.id for task in tasks(args.split) if task.template}
        for row in result["runs"]:
            expected = row["path"] == "C" and row["task_id"] not in templates
            if not row["first"] or not row["replay_passed"] or expected != row["reuse_d"]:
                raise SystemExit("a trusted control failed")
    print(f"Saved {len(result['runs'])} {result['kind']} runs")


if __name__ == "__main__":
    main()
