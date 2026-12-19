"""Selection takes only visible verdicts. Hidden verdicts are terminal."""

import argparse
import hashlib
import json
import tomllib
from dataclasses import asdict, dataclass
from pathlib import Path

from .suite import Task, rust_prompt, tasks

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
LOCK = HERE / "freeze.json"


@dataclass(frozen=True)
class Run:
    task_id: str
    path: str
    repeat: int


@dataclass(frozen=True)
class Score:
    first: bool
    final: bool


def schedule(split: str = "heldout") -> tuple[Run, ...]:
    """Rotate which path goes first across tasks and repetitions."""
    runs = []
    for repeat in range(1, 4):
        for index, task in enumerate(tasks(split)):
            paths = "ABCD" if task.template else "ABC"
            rotation = (index + repeat - 1) % len(paths)
            for path in paths[rotation:] + paths[:rotation]:
                runs.append(Run(task.id, path, repeat))
    return tuple(runs)


def select(first_visible: bool, repair_visible: bool | None = None) -> str | None:
    """Stop on a public pass. A failed first attempt may have one correction."""
    if type(first_visible) is not bool or (repair_visible is not None and type(repair_visible) is not bool):
        raise ValueError("expected Boolean visible verdicts")
    if first_visible:
        if repair_visible is not None:
            raise ValueError("a passing candidate cannot receive a repair")
        return "first"
    return "repair" if repair_visible else None


def score(
    task: Task, first_visible: bool, first_hidden: tuple[bool, ...],
    repair_visible: bool | None = None, repair_hidden: tuple[bool, ...] = (),
) -> Score:
    """Never turn absent evidence into a pass or use hidden evidence to choose."""
    selected = select(first_visible, repair_visible)
    for stage, verdicts in (("first", first_hidden), ("repair", repair_hidden)):
        count = len(task.hidden) if selected == stage else 0
        if len(verdicts) != count or any(type(verdict) is not bool for verdict in verdicts):
            raise ValueError(f"{stage} requires {count} hidden verdicts")
    first = first_visible and bool(first_hidden) and all(first_hidden)
    return Score(first, first or (selected == "repair" and bool(repair_hidden) and all(repair_hidden)))


def policy() -> dict:
    return tomllib.loads((HERE / "policy.toml").read_text(encoding="utf-8"))


def _digest(data) -> str:
    payload = json.dumps(data, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()
    return hashlib.sha256(payload).hexdigest()


def manifest() -> dict:
    """Hash rendered inputs as well as code, so implementation drift is visible."""
    files = [
        HERE / "policy.toml", ROOT / "Cargo.lock", ROOT / "Cargo.toml",
        ROOT / "docs/language.md", ROOT / "axon/examples/benchmark.rs",
    ]
    files.extend(HERE / name for name in ("__init__.py", "suite.py", "lists.py", "applications.py", "protocol.py"))
    for crate in ("intent", "axon", "cortex"):
        files.append(ROOT / crate / "Cargo.toml")
        files.extend((ROOT / crate / "src").rglob("*.rs"))
    inputs = {}
    for split in ("pilot", "heldout"):
        for task in tasks(split):
            inputs[f"{split}/{task.id}"] = _digest(
                [asdict(task), rust_prompt(task, "A"), rust_prompt(task, "B")]
            )
    return {
        "version": 1,
        "sha256": {p.relative_to(ROOT).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest() for p in files},
        "tasks": inputs,
        "schedule": _digest([asdict(run) for run in schedule()]),
    }


def verify_freeze() -> str:
    frozen = json.loads(LOCK.read_text(encoding="utf-8"))
    if frozen != manifest():
        raise ValueError("benchmark inputs changed after freeze")
    return _digest(frozen)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true", help="replace freeze after reviewing a protocol change")
    if parser.parse_args().write:
        LOCK.write_text(json.dumps(manifest(), sort_keys=True, indent=2) + "\n", encoding="utf-8")
    print(verify_freeze())
