"""Compare a complete frozen benchmark log without executing any candidates."""

import argparse
import json
import random
import re
from collections import Counter, defaultdict
from pathlib import Path

from . import protocol, runner
from .suite import Task, tasks

PAIRS = ("B-A", "C-B", "D-C", "C-A", "D-A", "D-B")
FAILURES = {"compiler", "mismatch", "crash", "encoding", "timeout", "budget", "provider", "interrupted"}


def _validate(row: dict) -> None:
    """Check the additional measurements used here after the runner verifies scores and routing."""
    for call in row["calls"]:
        for field in runner.USAGE:
            value = call.get(field)
            if value is not None and (type(value) is not int or value < 0):
                raise ValueError(f"invalid {field}")
    selected = bool(row["hidden"])
    if selected and row["path"] != "D" and not row["calls"]:
        raise ValueError("missing model calls")
    for key in ("latency_ms", "replay_ms"):
        value = row[key]
        if key == "replay_ms" and not selected:
            if value is not None:
                raise ValueError("unexpected replay time")
        elif type(value) is not int or value < 0:
            raise ValueError(f"invalid {key}")
    for key in ("replay_passed", "replay_matched"):
        if selected and type(row[key]) is not bool or not selected and row[key] is not None:
            raise ValueError("invalid replay evidence")
    if row["replay_matched"] and row["replay_passed"] != row["final"]:
        raise ValueError("replay disagrees with score")
    if type(row["reuse_d"]) is not bool or type(row["repaired"]) is not bool:
        raise ValueError("invalid routing or repair flag")
    for score, key in (("first", "first_failure"), ("final", "failure")):
        reason = row[key]
        if key == "first_failure" and row["failure"] == "interrupted" and reason is None:
            continue
        if (reason is None) != row[score] or (reason is not None and reason not in FAILURES):
            raise ValueError("failure and score disagree")
    if selected and next((f for f in row["hidden_failures"] if f is not None), None) != row["failure"]:
        raise ValueError("hidden failure disagrees with reason")


def _failure(row: dict, first: bool) -> str:
    reason = row["first_failure"] if first else row["failure"]
    selected = row["first_visible"] if first else bool(row["hidden"])
    if selected:
        return f"hidden {reason}"
    if reason in ("mismatch", "crash", "encoding"):
        return f"public {reason}"
    return reason or "interrupted"


def _sum_known(rows: list[dict], key: str) -> int | None:
    values = [row[key] for row in rows]
    return None if None in values else sum(values)


def _ratio(numerator, denominator) -> float | None:
    return numerator / denominator if numerator is not None and denominator else None


def _summarize(group: tuple[Task, ...], index: dict, path: str) -> dict:
    batches = [index[task.id, path] for task in group]
    rows = [row for batch in batches for row in batch]
    replay = [row for row in rows if row["replay_ms"] is not None]
    edits = [
        (original["final"], edited["final"])
        for task in group if task.edit_of
        for original, edited in zip(index[task.edit_of, path], index[task.id, path], strict=True)
    ]
    totals = {key: _sum_known(rows, key) for key in runner.USAGE}
    latency = sum(row["latency_ms"] for row in rows)
    result = dict(
        runs=len(rows), reused=sum(row["path"] != path for row in rows),
        calls=sum(len(row["calls"]) for row in rows), repairs=sum(row["repaired"] for row in rows),
        **totals, total_latency_ms=latency, mean_latency_ms=latency / len(rows),
        replays=len(replay), replay_passed=sum(row["replay_passed"] for row in replay),
        replay_matched=sum(row["replay_matched"] for row in replay),
        mean_replay_ms=_ratio(sum(row["replay_ms"] for row in replay), len(replay)),
        edits=len(edits), original_passes=sum(before for before, _ in edits),
        regressions=sum(before and not after for before, after in edits),
    )
    for stage in ("first", "final"):
        counts = [sum(row[stage] for row in batch) for batch in batches]
        result[stage] = sum(counts)
        result[f"{stage}_rate"] = result[stage] / len(rows)
        result[f"mixed_{stage}_tasks"] = sum(0 < count < len(batch) for count, batch in zip(counts, batches))
        result[f"{stage}_failures"] = Counter(_failure(row, stage == "first") for row in rows if not row[stage])
    result["microusd_per_correct"] = _ratio(totals["cost_microusd"], result["final"])
    return result


def _paired(group: tuple[Task, ...], summaries: dict, pair: str, stage: str, policy: dict) -> dict:
    """Each task has the same repeat count. Keep integer numerators until division."""
    candidate, _, baseline = pair
    clusters = defaultdict(list)
    for task in group:
        paths = summaries[task.id]["paths"]
        delta = paths[candidate][stage] - paths[baseline][stage]
        clusters[task.cluster].append(delta)
    repeats = summaries[group[0].id]["paths"][baseline]["runs"]
    blocks = [(sum(values), len(values) * repeats) for values in clusters.values()]

    def estimate(sample):
        return sum(delta for delta, _ in sample) / sum(size for _, size in sample)

    gain = estimate(blocks)
    interval = None
    if len(blocks) > 1 and all(delta / size == gain for delta, size in blocks):
        interval = [gain, gain]
    elif len(blocks) > 1:
        rng = random.Random(policy["seed"])
        count = policy["bootstrap_samples"]
        estimates = sorted(estimate(rng.choices(blocks, k=len(blocks))) for _ in range(count))
        tail = round((count - 1) * (1 - policy["confidence"]) / 2)
        interval = [estimates[tail], estimates[-tail - 1]]
    return dict(gain=gain, interval=interval)


def _compare(group, summaries, paths, pair, policy, eligible):
    candidate, _, baseline = pair
    effect = {stage: _paired(group, summaries, pair, stage, policy) for stage in ("first", "final")}
    new, old = paths[candidate], paths[baseline]
    # Dividing rounded means can turn a ratio exactly at the cap into a rejection.
    cost = None
    if new["microusd_per_correct"] is not None and old["microusd_per_correct"]:
        cost = (new["cost_microusd"] * old["final"]) / (old["cost_microusd"] * new["final"])
    latency = _ratio(new["total_latency_ms"], old["total_latency_ms"])
    final = effect["final"]
    meets = None
    if eligible and None not in (cost, latency, final["interval"]):
        meets = (
            final["gain"] >= policy["minimum_gain"] and final["interval"][0] > 0
            and cost <= policy["max_cost_ratio"] and latency <= policy["max_latency_ratio"]
        )
    return dict(**effect, cost_ratio=cost, latency_ratio=latency, criteria_met=meets)


def _scope(group, index, summaries, policy, eligible):
    missing = sum(len(index[task.id, "C"]) - len(index[task.id, "D"]) for task in group)
    paths = {path: _summarize(group, index, path) for path in ("ABC" if missing else "ABCD")}
    complete = all(stats[key] is not None for stats in paths.values() for key in runner.USAGE)
    comparisons = {
        pair: _compare(group, summaries, paths, pair, policy, eligible and complete)
        for pair in PAIRS if pair[0] in paths
    }
    return dict(tasks=len(group), clusters=len({task.cluster for task in group}),
                missing_d=missing, paths=paths, comparisons=comparisons)


def _decidable(scope: dict) -> bool:
    return not scope["missing_d"] and all(
        effect["criteria_met"] is not None for effect in scope["comparisons"].values()
    )


def _decision(report: dict) -> tuple[str | None, str]:
    if report["kind"] == "control":
        return None, "Offline fixtures only. Collect a calibrated pilot and held-out model measurements."
    if report["split"] == "pilot":
        return None, "Pilot only. Calibrate the budgets before measuring the held-out tasks."
    overall = report["overall"]
    if overall["missing_d"]:
        return None, "D lacks verified matching traces. Investigate the missing routes."
    comparisons = overall["comparisons"]
    if not _decidable(overall):
        return None, "Unknown usage, an undefined ratio or insufficient clusters prevents a decision."
    policy = report["policy"]

    def meets(pair):
        return comparisons[pair]["criteria_met"]

    def gain(pair):
        return comparisons[pair]["final"]["gain"]

    def upper(pair):
        return comparisons[pair]["final"]["interval"][1]

    if meets("D-C") and meets("D-A") and gain("D-C") > gain("D-A") / 2:
        return "D", "Templates provide most of the gain. Expand tested operations and keep fallback narrow."
    if meets("C-B") and meets("C-A"):
        return "C", "Extend the restricted language only in families where C improves on B within limits."
    if meets("B-A") and max(upper("C-B"), upper("D-B")) < policy["minimum_gain"]:
        return "B", "Prioritize structured Intent, executable checks and direct Rust generation."
    if all(
        upper(pair) <= 0 and comparisons[pair]["cost_ratio"] > 1
        and comparisons[pair]["latency_ratio"] * policy["max_latency_ratio"] >= 1
        for pair in ("B-A", "C-A", "D-A")
    ):
        return "A", "Keep direct Rust as the baseline. Retain behavioral checks and defer language expansion."
    return None, "No clear choice within the limits. Add fresh tasks targeting uncertain comparisons."


def analyze(path: Path) -> dict:
    """Produce descriptive evidence for any complete log and decisions for eligible measurements."""
    data = runner.load_results(path)
    eligible = data["kind"] == "measurement" and data["split"] == "heldout"
    if eligible:
        if not isinstance(data["pins"]["model"], str) or not data["pins"]["model"].strip():
            raise ValueError("missing model identifier")
        for digest in (data["pins"]["runner_sha256"], data["pins"]["provider_sha256"], data.get("pilot_sha256")):
            if not digest or not re.fullmatch("[0-9a-f]{64}", digest):
                raise ValueError("invalid measurement fingerprint")
    group, policy = tasks(data["split"]), protocol.policy()
    index = defaultdict(list)
    for row in data["runs"]:
        _validate(row)
        index[row["task_id"], row["path"]].append(row)
        if row["reuse_d"]:
            index[row["task_id"], "D"].append(row)

    summaries = {}
    for task in group:
        paths = {}
        ids = [task.id, task.edit_of] if task.edit_of else [task.id]
        for name in "ABCD":
            if all(len(index[key, name]) == len(index[key, "A"]) for key in ids):
                paths[name] = _summarize((task,), index, name)
        summaries[task.id] = dict(family=task.family, cluster=task.cluster, edit_of=task.edit_of, paths=paths)

    def scope(members):
        return _scope(members, index, summaries, policy, eligible)

    families = {family: scope(tuple(task for task in group if task.family == family))
                for family in sorted({task.family for task in group})}
    report = dict(kind=data["kind"], split=data["split"], freeze=data["freeze"], pins=data["pins"],
                  pilot_sha256=data.get("pilot_sha256"), policy=policy, scheduled_runs=len(data["runs"]),
                  scheduled_calls=sum(len(row["calls"]) for row in data["runs"]),
                  tasks=summaries, families=families, overall=scope(group))
    preferred, reason = _decision(report)
    failures = Counter()
    if _decidable(report["overall"]):
        paths = report["overall"]["paths"]
        if preferred:
            failures.update(paths[preferred]["final_failures"])
        else:
            failures.update(_failure(row, False) for row in data["runs"] if not row["final"])
    report["decision"] = dict(preferred_path=preferred, reason=reason,
                              next_failure=failures.most_common(1)[0][0] if failures else None)
    return report


def _number(value) -> str:
    return "n/a" if value is None else f"{value:.3f}"


def _effect(effect: dict) -> str:
    gain = f"{100 * effect['gain']:+.1f}"
    if effect["interval"] is None:
        return gain
    low, high = effect["interval"]
    return f"{gain} [{100 * low:+.1f}, {100 * high:+.1f}]"


def note(report: dict) -> str:
    decision = report["decision"]
    calls = report["scheduled_calls"]
    if report["kind"] == "control":
        usage = (f"{calls} fixture calls used prepared answers. No model requests were made.\n"
                 "Timings reflect only the offline harness.")
    else:
        usage = f"{calls} model requests recorded, including repairs and interruptions."
    lines = [
        f"# Synapse benchmark ({report['kind']}, {report['split']})", "",
        f"**Preferred path** {decision['preferred_path'] or 'deferred'}. {decision['reason']}", "",
        f"**Next failure to investigate** {decision['next_failure'] or 'undetermined'}.", "",
        f"{report['scheduled_runs']} scheduled runs. Freeze `{report['freeze']}`.", "",
        "A uses prose to generate Rust. B uses structured Intent to generate Rust.",
        "C generates Synapse from Intent without templates. D enables templates.",
        "Both C and D compile Synapse to Rust.", "",
        usage, "D includes verified C repeats. Those calls count only once in the total.", "",
        "Correctness includes failures. Mixed counts tasks whose final scores vary across repeats.",
        "Replay shows passes and reproduced verdicts among selected programs.",
        "Edit losses count regressions among passing originals.", "",
    ]
    policy = report["policy"]
    lines.extend([
        f"Paired gains in percentage points use {policy['confidence']:.0%} cluster bootstrap intervals.",
        f"Require a final gain of at least {100 * policy['minimum_gain']:g} points with a positive lower bound,",
        f"cost ratio at most {policy['max_cost_ratio']:.2f} and latency ratio at most "
        f"{policy['max_latency_ratio']:.2f}.",
        "Unavailable or inapplicable values appear as n/a.", "",
    ])
    names = {"overall": "Overall", "api": "API applications", "cli": "Command-line applications", "list": "Lists"}
    for label, scope in {"overall": report["overall"], **report["families"]}.items():
        lines.extend([
            f"## {names[label]}", "", f"Tasks {scope['tasks']} · Clusters {scope['clusters']}", "",
            "| Path | Runs | Reused | First | Final | Mixed | Calls | Repairs | µUSD/correct | Mean ms |",
            "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
        ])
        for name, stats in scope["paths"].items():
            lines.append(
                f"| {name} | {stats['runs']} | {stats['reused']} | {stats['first_rate']:.1%} | "
                f"{stats['final_rate']:.1%} | {stats['mixed_final_tasks']} | {stats['calls']} | "
                f"{stats['repairs']} | {_number(stats['microusd_per_correct'])} | {_number(stats['mean_latency_ms'])} |"
            )
        lines.extend([
            "", "| Path | Replays | Passed | Matched | Replay ms | Edit losses | Final failures |",
            "| --- | ---: | ---: | ---: | ---: | ---: | --- |",
        ])
        for name, stats in scope["paths"].items():
            failures = ", ".join(f"{key} ({count})" for key, count in stats["final_failures"].items())
            losses = f"{stats['regressions']}/{stats['original_passes']}" if stats["original_passes"] else "n/a"
            lines.append(
                f"| {name} | {stats['replays']} | {stats['replay_passed']} | {stats['replay_matched']} | "
                f"{_number(stats['mean_replay_ms'])} | {losses} | {failures or 'none'} |"
            )
        if scope["missing_d"]:
            lines.extend(["", f"D omitted for {scope['missing_d']} unverified routes."])
        lines.extend([
            "", "| Pair | First gain | Final gain | Cost ratio | Latency ratio | Meets criteria |",
            "| --- | ---: | ---: | ---: | ---: | --- |",
        ])
        for pair, effect in scope["comparisons"].items():
            status = {None: "n/a", True: "yes", False: "no"}[effect["criteria_met"]]
            lines.append(
                f"| {pair} | {_effect(effect['first'])} | {_effect(effect['final'])} | "
                f"{_number(effect['cost_ratio'])} | {_number(effect['latency_ratio'])} | {status} |"
            )
        lines.append("")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path, help="path to results.json")
    parser.add_argument("--json", action="store_true", help="include task details and provenance in JSON")
    args = parser.parse_args()
    try:
        report = analyze(args.results)
        print(json.dumps(report, indent=2, allow_nan=False) if args.json else note(report))
    except (OSError, ValueError, TypeError, KeyError, AttributeError, OverflowError):
        parser.error("expected a complete, valid results.json matching this freeze")


if __name__ == "__main__":
    main()
