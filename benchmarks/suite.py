"""Public descriptions and executable case formats for the four paths."""

import json
from dataclasses import asdict, dataclass, field
from pathlib import Path

RUST = {"Int": "i64", "Bool": "bool", "String": "String", "List<Int>": "Vec<i64>"}


@dataclass(frozen=True)
class Function:
    name: str
    params: tuple[tuple[str, str], ...]
    output: str

    @property
    def rust_signature(self) -> str:
        name = "run" if self.name == "main" else self.name
        params = ", ".join(f"{name}: {RUST[ty]}" for name, ty in self.params)
        return f"pub fn {name}({params}) -> {RUST[self.output]}"

    @property
    def synapse_signature(self) -> str:
        params = ", ".join(f"{ty} {name}" for name, ty in self.params)
        return f"function {self.name}({params}) -> {self.output}"


@dataclass(frozen=True)
class Call:
    function: str
    xs: tuple[int, ...]
    expected: int | tuple[int, ...]

    def example(self) -> str:
        return f"{self.function}({json.dumps(self.xs)}) -> {json.dumps(self.expected)}"


@dataclass(frozen=True)
class Invocation:
    args: tuple[str, ...]
    stdout: str
    env: dict[str, str] = field(default_factory=dict)
    stderr: str = ""
    status: int = 0

    def example(self) -> str:
        return json.dumps(asdict(self), ensure_ascii=False, sort_keys=True)


@dataclass(frozen=True)
class Task:
    id: str
    family: str
    cluster: str
    functions: tuple[Function, ...]
    intent: str
    prose: str
    visible: tuple[Call, ...] | tuple[Invocation, ...]
    hidden: tuple[Call, ...] | tuple[Invocation, ...]
    reference: tuple[str, ...]
    mutant: tuple[str, ...]
    template: bool = False
    edit_of: str | None = None
    modules: dict[str, str] = field(default_factory=dict)
    apis: tuple[tuple[str, Function], ...] = ()


def tasks(split: str = "heldout") -> tuple[Task, ...]:
    from . import applications, lists

    if split == "pilot":
        return (*lists.pilot(), *applications.pilot())
    if split == "heldout":
        return (*lists.heldout(), *applications.cli(), *applications.api())
    raise ValueError(f"unknown split {split!r}")


def rust_prompt(task: Task, path: str, diagnostic: str | None = None) -> str:
    """Only pass compiler or public-case feedback before hidden evaluation."""
    if path not in ("A", "B"):
        raise ValueError("Rust paths are A and B")
    lines = [
        "Write Rust 2024 source for the following public functions. Return source only.",
        "No main, external crates, unsafe code, files, network, processes or environment access.",
        *(fn.rust_signature for fn in task.functions),
    ]
    if task.family == "list":
        lines.append("Use pure functions. Keep duplicates. Implement every declared step and pipeline.")
    else:
        lines.append(
            "Implement main as run. The supplied CLI wrapper parses the arguments and environment, "
            "prints the returned integer with a newline and handles all parsing errors and exit codes. "
            "Use println! for builtins.print and Rust string operations for builtins.concat."
        )
    for module, fn in task.apis:
        lines.append(f"Provided in crate::{module} as {fn.rust_signature}")
    lines.append(task.prose if path == "A" else task.intent)
    if diagnostic is not None:
        lines.extend(["Repair this failure and return the complete source only.", diagnostic])
    return "\n".join(lines)


def training_examples() -> tuple[tuple[str, tuple[str, ...]], ...]:
    """Development pairs only. No test oracle or held-out variant is eligible."""
    return tuple((task.intent, task.reference) for task in tasks("pilot"))


def _applications(cases: tuple[Invocation, ...]) -> str:
    blocks = []
    for case in cases:
        lines = ["[[application]]"]
        for key in ("args", "stdout", "stderr", "status"):
            lines.append(f"{key} = {json.dumps(getattr(case, key), ensure_ascii=False)}")
        lines.extend(f"env.{name} = {json.dumps(value, ensure_ascii=False)}" for name, value in case.env.items())
        blocks.append("\n".join(lines))
    return "\n\n".join(blocks) + "\n"


def write_project(root: Path, task: Task) -> None:
    """Create only public inputs in a fresh project."""
    src = root / "src"
    src.mkdir(parents=True)
    (root / "synapse.toml").write_text(
        '[project]\nname = "bench"\nversion = "0.1.0"\n[build]\nentry = "src/main.intent"\n',
        encoding="utf-8",
    )
    (src / "main.intent").write_text(task.intent, encoding="utf-8")
    for name, source in task.modules.items():
        (src / f"{name}.synapse").write_text(source, encoding="utf-8")
    if task.family != "list":
        (root / "examples.toml").write_text(_applications(task.visible), encoding="utf-8")


def examples(cases: tuple[Call, ...]) -> str:
    return "    examples:\n" + "".join(f"      - {case.example()}\n" for case in cases)


def write_hidden(root: Path, task: Task) -> None:
    """Only in a private replay copy, after the last generation and selection."""
    if task.family == "list":
        header = task.intent.removesuffix(examples(task.visible))
        if header == task.intent:
            raise ValueError("expected examples on the last declaration")
        (root / "src/main.intent").write_text(header + examples(task.hidden), encoding="utf-8")
    else:
        (root / "examples.toml").write_text(_applications(task.hidden), encoding="utf-8")
