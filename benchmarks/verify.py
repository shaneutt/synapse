"""Compile the reviewed local controls only. Never use this runner for model output."""

import argparse
import os
import subprocess
import tempfile
from pathlib import Path

from .protocol import ROOT, verify_freeze
from .suite import Task, tasks, write_hidden, write_project


# Distinctive private outputs detect leakage even without the corresponding inputs.
PILOT_ANSWERS = ("violetviolet", "15129", "-971")


def _mismatch(result: subprocess.CompletedProcess[str]) -> bool:
    """An application crash can also report a stdout difference."""
    failed = ("expected exit ", "process failed", "timed out", "stderr expected ")
    return (
        result.returncode == 1
        and ", actual " in result.stderr
        and not any(marker in result.stderr for marker in failed)
    )


def _verify(bridge: Path, task: Task, mode: str, replies: tuple[str, ...], *, wrong=False, repair=False):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        write_project(root, task)
        paths = []
        for index, code in enumerate(replies):
            path = root / f"reply-{index}.synapse"
            path.write_text(code, encoding="utf-8")
            paths.append(path)

        def run(*args):
            return subprocess.run(
                [bridge, *args], cwd=root, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60
            )

        def check(result, expected):
            if result.returncode or result.stdout.strip() != str(expected):
                raise ValueError(f"{task.id} {mode} expected {expected} passes: {result.stdout} {result.stderr}")

        check(run(mode, root, *paths), len(task.visible))
        prompts = [path.read_text(encoding="utf-8") for path in sorted(root.glob("prompt-*.txt"))]
        if len(prompts) != len(replies):
            raise ValueError(f"{task.id} unexpected number of provider calls")
        for prompt in prompts:
            if any(case.example() in prompt for case in task.hidden) or any(
                marker in prompt for marker in PILOT_ANSWERS
            ):
                raise ValueError(f"{task.id} hidden example in generation or repair")
            if any(case.example() not in prompt for case in task.visible):
                raise ValueError(f"{task.id} missing public example")
            for _, api in task.apis:
                params = ", ".join(ty for _, ty in api.params)
                if f"{api.name}({params}) -> {api.output}" not in prompt:
                    raise ValueError(f"{task.id} missing API {api.name}")
        if sum("REPAIR " in prompt for prompt in prompts) != int(repair):
            raise ValueError(f"{task.id} unexpected repair count")

        write_hidden(root, task)
        result = run("replay", root)
        if not wrong:
            check(result, len(task.hidden))
        elif not _mismatch(result):
            raise ValueError(f"{task.id} mutant must produce a hidden mismatch: {result.stderr}")


def _controls(bridge: Path, task: Task) -> None:
    if task.template:
        _verify(bridge, task, "auto", ())
    # With templates enabled, non-eligible tasks must consume every reply.
    _verify(bridge, task, "model" if task.template else "auto", task.reference)
    _verify(bridge, task, "model", task.mutant, wrong=True)
    if task.id == "pilot_pipeline":
        _verify(bridge, task, "model", ("invalid", *task.reference), repair=True)
    if task.id == "keep_negative":
        wrong = task.reference[0].replace("x < 0", "x > 0")
        _verify(bridge, task, "model", (wrong, *task.reference), repair=True)


def verify(pilot_only: bool) -> None:
    verify_freeze()
    subprocess.run(
        ["cargo", "build", "--offline", "--locked", "-p", "axon", "--example", "benchmark"],
        cwd=ROOT, check=True,
    )
    target = ROOT / os.environ.get("CARGO_TARGET_DIR", "target")
    bridge = target / "debug/examples/benchmark"
    suite = tasks("pilot") if pilot_only else tasks("pilot") + tasks()
    errors = []
    for task in suite:
        try:
            _controls(bridge, task)
        except (ValueError, subprocess.TimeoutExpired) as error:
            errors.append(f"{task.id}: {error}")
        else:
            print(f"{task.id} passed reference and rejected control", flush=True)
    if errors:
        raise SystemExit("\n".join(errors))
    print(f"Verified {len(suite)} reference programs and {len(suite)} negative controls")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pilot", action="store_true", help="only exercise the development split")
    verify(parser.parse_args().pilot)
