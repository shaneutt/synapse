# Synapse comparison report

**Decision deferred.** We verified the [benchmark](README.md) offline
with prepared answers. No hosted or local model ran. We cannot yet tell
whether structured Intent, the restricted language or templates improve
model-generated programs. Axon's default provider remains the Claude CLI.
No model was selected, tuned or packaged.

## What the controls established

Across the five pilot and 36 held-out tasks, all 41 reference programs
passed the public and hidden checks. All 41 deliberately wrong variants
passed the public checks and failed at least one hidden case with a
mismatch. These controls show why public examples alone are insufficient.

We then ran the full schedules with three repetitions per task. A and B
produced Rust from prose and structured Intent respectively. C and D
compiled Intent through Synapse with templates disabled and enabled
respectively. Each fixture supplied a reviewed answer whenever a path
requested code.

| Split | Scheduled runs | Fixture calls | First passes | Final passes | Passing replays |
| --- | ---: | ---: | ---: | ---: | ---: |
| Pilot | 48 | 48 | 48 | 48 | 48 |
| Held-out | 342 | 330 | 342 | 342 | 342 |

For the held-out split, A, B and C each ran 108 times. D ran 18 times
on the six template tasks and reused 90 C results after matching traces.
The table counts each scheduled run once. A run can use zero or multiple
calls. No scheduled control needed a repair. All replays reproduced
the original verdicts.

To reproduce, follow the [reference and variant checks](README.md) and
[offline schedules](running.md#check-the-harness-offline), then
[analyze each log](README.md#analyze-one-complete-log). The runs used
Linux x86-64, Rust 1.97.1, Python 3.14.10 and bubblewrap 0.12.0.
`python3 -B -m benchmarks.protocol` should print the frozen input digest
`27a6d5a8a5486ee00199e06ed4bf76c24ee128fec1dfe25df11a2ef55bc818a6`.

## What would justify a change

The fixtures have synthetic token counts. Timings capture only the
harness. Model accuracy, cost per correct program, latency, local startup
time and peak memory remain unknown. The published tasks cover a narrow
range of small programs and related edits. Exposure to these tasks could
bias a future model comparison.

1. With an approved budget and pinned hosted model, [calibrate the pilot
   and run the held-out comparison](running.md#measure-one-pinned-model).
   Apply the [paired criteria](README.md#prespecified-comparison) including
   uncertainty, cost and latency. If results are inconclusive, add fresh
   tasks before picking a path.
2. On a supported path, [compare an unchanged local model](local.md) on
   the intended hardware under explicit resource limits. Investigate
   failures on development tasks. Try focused examples or grammar guidance
   for syntax errors. Skip tuning if the base already meets the target.
3. Consider tuning only for recurring errors that training could address.
   Use reviewed pairs that pass independent tests. Exclude evaluation
   tasks, related variants and hidden cases. Compare the tuned and unchanged
   models on fresh, untouched tasks under identical limits. Score the
   resulting programs end to end.
4. If neither local model is competitive, retain the best supported
   provider and report the gap. Before distributing any weights, verify
   distribution terms and document measured hardware requirements.
