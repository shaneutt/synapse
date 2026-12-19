"""Run a CPU-only GGUF offline and compare on the hosted model's preferred path."""

import argparse
import json
import math
import os
import platform
from pathlib import Path

from . import analyze, runner
from .suite import tasks
from .transport import CommandProvider, ProviderError

BACKEND = "llama.cpp-cpu-private-loopback"
TOOLCHAIN = ("runner_sha256", "python", "rustc", "bubblewrap", "binaries_sha256")
LIMITS = {"min_final_rate", "max_mean_latency_ms", "max_startup_ms", "max_peak_rss_kib"}


class LocalError(ValueError):
    """A configuration or evidence error safe to display without log contents."""


def _hardware():
    with Path("/proc/cpuinfo").open() as info:
        cpu = next((line.partition(":")[2].strip() for line in info if line.startswith("model name")), None)
    return dict(arch=platform.machine(), cpu=cpu, logical_cpus=len(os.sched_getaffinity(0)),
                ram_kib=os.sysconf("SC_PHYS_PAGES") * os.sysconf("SC_PAGE_SIZE") // 1024,
                kernel=platform.release())


def _limits(values):
    if values is None:
        return None
    if not isinstance(values, dict) or values.keys() != LIMITS or any(
        type(v) not in (int, float) or not math.isfinite(v) or v <= 0 for v in values.values()
    ) or values["min_final_rate"] > 1:
        raise LocalError("invalid local requirements")
    return values


def provider(server: Path, gguf: Path, model: str, limits=None) -> CommandProvider:
    """Mount only the selected model, trusted tools and a fresh client in one network namespace."""
    if not server.is_file() or not os.access(server, os.X_OK) or not gguf.is_file():
        raise LocalError("supply a llama-server executable and a single GGUF file")
    command = [
        "bwrap", "--unshare-all", "--unshare-user", "--unshare-net", "--unshare-pid",
        "--disable-userns", "--die-with-parent", "--cap-drop", "ALL", "--hostname", "local",
        "--clearenv", "--setenv", "PATH", "/usr/bin", "--setenv", "LANG", "C.UTF-8",
        "--proc", "/proc", "--dev", "/dev", "--size", "268435456", "--tmpfs", "/tmp",
        "--chdir", "/tmp", "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
        "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib64", "/lib64",
        "--ro-bind", str(server.resolve()), "/llama-server", "--ro-bind", str(gguf.resolve()), "/model.gguf",
        "--ro-bind", str(Path(__file__).with_name("llama.py").resolve()), "/provider.py",
        "--", "/usr/bin/python3", "-I", "/provider.py",
    ]
    adapter = CommandProvider(command, model)
    adapter.pins["local"] = dict(backend=BACKEND, hardware=_hardware(), limits=_limits(limits))
    return adapter


def _hosted(path):
    report = analyze.analyze(path)
    if "local" in report["pins"] or not report["decision"]["preferred_path"]:
        raise LocalError("a held-out hosted measurement with a preferred path is required")
    return report


def _match(hosted, pins):
    if pins["provider_sha256"] == hosted["pins"]["provider_sha256"]:
        raise LocalError("expected different hosted and local providers")
    if any(not pins[key] or pins[key] != hosted["pins"][key] for key in TOOLCHAIN):
        raise LocalError("runner or toolchain differs from the hosted measurement")


def _metrics(rows, path):
    calls = [call for row in rows if row["path"] == path or (path == "D" and row["reuse_d"])
             for call in row["calls"]]
    measured = []
    for call in calls:
        startup, rss, latency = (call.get(key) for key in ("startup_ms", "peak_rss_kib", "latency_ms"))
        if any(v is not None and (type(v) is not int or v < 0) for v in (startup, rss, latency)):
            raise LocalError("invalid local call metrics")
        if None not in (startup, rss, latency):
            if not rss or startup > latency:
                raise LocalError("inconsistent local call metrics")
            measured.append((startup, rss, latency))
    return dict(
        calls=len(calls), measured_calls=len(measured),
        max_startup_ms=max((startup for startup, _, _ in measured), default=None),
        max_peak_rss_kib=max((rss for _, rss, _ in measured), default=None),
        mean_startup_ms=sum(s for s, _, _ in measured) / len(measured) if measured else None,
        mean_call_ms=sum(t for _, _, t in measured) / len(measured) if measured else None,
    )


def compare(hosted_log: Path, local_log: Path) -> dict:
    """Reuse frozen scoring and D routing. A missing cost cannot drive path selection."""
    hosted, local = _hosted(hosted_log), analyze.analyze(local_log)
    path = hosted["decision"]["preferred_path"]
    setup = local["pins"].get("local", {})
    if (local["kind"] != "measurement" or local["split"] != "heldout" or setup.get("backend") != BACKEND
            or not setup.get("hardware") or path not in local["overall"]["paths"]):
        raise LocalError("expected a complete held-out local measurement on the preferred path")
    _match(hosted, local["pins"])
    stats = local["overall"]["paths"][path]
    metrics = _metrics(runner.load_results(local_log)["runs"], path)
    limits = _limits(setup["limits"])
    meets = None
    tokens_known = None not in (stats["input_tokens"], stats["output_tokens"])
    if limits and tokens_known and metrics["measured_calls"] == stats["calls"] > 0:
        meets = (
            stats["final_rate"] >= limits["min_final_rate"]
            and stats["mean_latency_ms"] <= limits["max_mean_latency_ms"]
            and metrics["max_startup_ms"] <= limits["max_startup_ms"]
            and metrics["max_peak_rss_kib"] <= limits["max_peak_rss_kib"]
        )
    paired = {
        task.id: {"paths": {"L": local["tasks"][task.id]["paths"][path],
                            "H": hosted["tasks"][task.id]["paths"][path]}}
        for task in tasks()
    }
    return dict(
        freeze=local["freeze"], preferred_path=path, local_metrics=metrics, meets_local_limits=meets,
        local_minus_hosted=analyze._paired(tasks(), paired, "L-H", "final", hosted["policy"]),
        hosted=dict(pins=hosted["pins"], **hosted["overall"]["paths"][path]),
        local=dict(pins=local["pins"], **stats),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    run = commands.add_parser("run", help="run a local pilot or the frozen schedule")
    run.add_argument("directory", type=Path)
    run.add_argument("--live", action="store_true", required=True, help="explicitly enable local inference")
    run.add_argument("--server", type=Path, required=True)
    run.add_argument("--gguf", type=Path, required=True)
    run.add_argument("--model", required=True, help="exact local model ID and quantization")
    run.add_argument("--limits", type=Path, help="optional JSON file with local requirements")
    run.add_argument("--split", choices=("pilot", "heldout"), required=True)
    run.add_argument("--pilot", type=Path)
    run.add_argument("--hosted", type=Path)
    report = commands.add_parser("compare", help="compare two completed logs without running a model")
    report.add_argument("hosted", type=Path)
    report.add_argument("local", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "compare":
            print(json.dumps(compare(args.hosted, args.local), allow_nan=False, indent=2))
            return
        if args.split == "heldout" and not (args.hosted and args.pilot):
            parser.error("heldout requires --hosted and --pilot")
        if args.split == "pilot" and (args.hosted or args.pilot):
            parser.error("only heldout accepts --hosted and --pilot")
        hosted = _hosted(args.hosted) if args.hosted else None
        limits = json.loads(args.limits.read_bytes()) if args.limits else None
        if args.limits and limits is None:
            raise LocalError("expected an object with all four local requirements")
        adapter = provider(args.server, args.gguf, args.model, limits)
        if hosted:
            _match(hosted, runner._pins(adapter))
        runner.run_schedule(args.directory, args.split, adapter, args.pilot)
    except (LocalError, ProviderError) as error:
        parser.error(str(error))
    except (OSError, ValueError, TypeError, KeyError, AttributeError, OverflowError):
        parser.error("check the local configuration, private output directory and measurement logs")


if __name__ == "__main__":
    main()
