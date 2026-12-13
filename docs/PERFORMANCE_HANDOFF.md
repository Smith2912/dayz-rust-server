# Performance agent handoff — 120-player tick latency

**First experiment** — Run the same 120-player simulation through sequential and parallel replication on the same machine. Measure where workers spend their time before changing the threading model. The objective is zero missed 30 Hz deadlines across 216,000 ticks while preserving every update, client and object.

## Evidence

The [benchmark reports](performance-baseline.json) contain the original microsecond measurements. The table uses milliseconds. All runs used release binaries on shared x86_64 Linux with a four-CPU quota. Each long run advanced two simulated hours. It ran as fast as possible without sleeping between ticks.

| Run | Players | Ticks | p50 | p99 | Last 250 p99 | Max | Misses |
|---|---:|---:|---:|---:|---:|---:|---:|
| Control | 12 | 216,000 | 0.028 | 0.226 | 0.108 | 8.551 | 0 |
| Concurrent builds | 120 | 216,000 | 1.744 | 9.350 | 4.861 | 305.007 | 156 |
| No concurrent builds | 120 | 216,000 | 1.551 | 6.608 | 14.461 | 124.622 | 56 |
| Control with timers | 12 | 216,000 | 0.028 | 0.166 | 0.140 | 10.660 | 0 |
| First profile | 120 | 10,000 | 1.612 | 5.601 | 7.554 | 64.129 | 2 |
| Repeat profile | 120 | 10,000 | 1.594 | 6.770 | 3.804 | 156.686 | 7 |
| After main merge | 120 | 10,000 | 1.990 | 7.488 | 7.365 | 57.987 | 4 |

The first three runs predate the per-stage timers. Two subsequent 10,000-tick runs before the main merge timed the slowest individual ticks. Replication took **61.68 of 64.13 ms** on tick 579 and **156.11 of 156.69 ms** on tick 115. Neither was a scheduled client replacement tick. These are elapsed times including waits. The data cannot distinguish CPU work from scheduler stalls or attribute all long-run misses to replication.

After merging main at `6eb8074`, the [merged benchmark](https://github.com/Smith2912/dayz-rust-server/commit/5cbdd3ec4906c350ce8e8cbd6756d9cd874cd545) still failed. Replication took **51.20 of 57.99 ms** on tick 6,005, and AI plus mission work took 6.45 ms. Use the merged code for new comparisons. The pre-merge measurements provide historical context only.

## Reproduce from the repository root

Follow [Linux setup](LINUX_AND_SOAK.md#build-and-run) first. Build once, let compilation finish, then run the binary directly. This Bash example saves each report even when the performance check fails.

```bash
set -eu
cargo build --release --offline --locked -p dayz-bootstrap --example server_load_bench
bench="${CARGO_TARGET_DIR:-target}/release/examples/server_load_bench"
out=$(mktemp -d)
echo "Reports in $out"
git rev-parse HEAD > "$out/revision"
rustc -Vv > "$out/toolchain"
failed=0
run_soak() {
    rc=0
    "$bench" --simulate "$1" "$2" > "$out/$3.json" || rc=$?
    printf '%s exit=%d\n' "$3" "$rc" | tee -a "$out/status"
    [ "$rc" -le 1 ] && [ -s "$out/$3.json" ] || exit 1
    if [ "$rc" -eq 1 ]; then failed=1; fi
}
run_soak 120 10000 profile
run_soak 12 216000 control
run_soak 120 216000 full
[ "$failed" -eq 0 ]
```

Exit 1 with a complete JSON report means a check failed. Inspect `flatness_passed`, the count fields and both latency thresholds. An empty report or a panic is a separate execution failure. Keep failed trials. Record CPU model, affinity, worker count, build flags and cgroup CPU quota. Compare changes against a fresh run from the same source revision before optimization. Alternate baseline and candidate on the same host, with profiling disabled for final timings.

## Investigation order

1. **Localize the long ticks.** In [the soak harness](../crates/dayz-bootstrap/examples/server_load_bench.rs), extend `bench_sustained_soak` with bounded samples for every missed deadline and a small sample of normal ticks. Record the simulation tick, each stage duration, client and object counts, changed entities, bytes emitted and pending removals. Flush after timing. Capture p99.9 and the longest run of consecutive misses. The current JSON reports a breakdown for only the slowest tick.
2. **Separate waiting from computation.** In [world_runtime.rs](../crates/dayz-world/src/world_runtime.rs), time `prepare_dirty_wire_slab`, worker launch, each chunk, joins, merge and `finish_replication_tick` separately. Record per-worker CPU time alongside elapsed time. Compare context switches and Linux cgroup `cpu.stat` throttling deltas. A slow join may reflect a late worker, uneven visibility sets or host scheduling. Worker durations overlap, so compare the slowest chunk with total elapsed time.
3. **Hold the workload fixed.** Compare `tick_replication_into` with `tick_replication_parallel_into` at 120 clients with identical buffer reuse. The latter checks available parallelism and creates scoped threads each tick at 16+ clients with multiple workers. The 12-player control also has fewer objects and AI. It cannot isolate threading cost. If launch or join delays dominate, try a bounded persistent pool and a measured sequential cutoff. Keep deterministic client order and a single completion barrier before purging.
4. **Profile allocation and copying.** Inspect `process_single_client` and [bubble refresh](../crates/dayz-world/src/bubble.rs). Count per-chunk temporary vectors and sets, per-client dirty-slice scans and packet copies from the shared wire slab. Try reusable bounded scratch space first. Preserve lifetimes through dispatch and reliable retransmission. Report retained capacity as well as allocations per tick.
5. **Check the next bottleneck.** In the first short profile, AI and mission work averaged 0.684 ms versus 0.806 ms for replication. [Creature AI](../crates/dayz-world/src/creature_ai.rs) uses a 4,096-agent parallel threshold, so this 500-agent workload uses the sequential path. Profile target selection, visibility and collision work before adding parallelism.

## Coverage and acceptance

- **Keep the workload intact.** Each full run uses 120 players, 500 AI and 2,000 background objects. Replace two clients every ten ticks after tick zero and four objects every tick. Expect 43,198 client replacements and 864,000 object replacements. After the final forced refresh, require 120 clients, 500 AI, 2,120 registry entries, matching slot and grid counts, and zero pending purges. Track the backlog before the refresh as well. The timing vector alone holds about 1.65 MiB for 216,000 samples.
- **Keep the existing checks.** Maximum tick must be strictly below 33,333 µs and the last 250 ticks must have p99 at most 15,000 µs. The separate miss counter uses the exact 30 Hz interval. Report both. Repeat the full run at least three times for performance sign-off, showing every maximum, miss count, full-run p99, late p99 and peak RSS. Report improvements separately from a pass if any trial fails.
- **Prove equivalent output.** Run `cargo test --offline --locked -p dayz-world --test world_runtime_and_economy tick_replication_parallel_matches_sequential_identically_across_64_clients -- --exact` and `cargo test --workspace --offline --locked`. Extend parity coverage across 15, 16 and 120 clients with disconnects, deferred creates, deletes, forced refreshes and worker-count changes. Compare sorted client IDs, packet bytes and reliable versus unreliable channels. Never skip simulation work or decrease update cadence to hit the budget.
- **Check transfer to the server.** The benchmark calls the allocating wrapper and drops the batches. [Stage 4](../crates/dayz-bootstrap/src/bin/dayz_server/stage4.rs) reuses its output vector and dispatches only when sessions exist. [Linux smoke tests](../scripts/linux-smoke.py) register companions without connected gameplay sessions. Add a simulated connected-session case that verifies nonzero replication, delivery and queue drainage. Measure dispatch, encryption, UDP and persistence separately. The [dedicated loop](../crates/dayz-bootstrap/src/bin/dayz_server/dedicated.rs) defaults to a 10 ms interval and reports work percentiles over up to 1,024 recent ticks. Its measurements are separate from the 30 Hz harness.

Return the before/after JSON, revision IDs, commands, host details, test results and an explanation of which measured cost changed. Keep the underlying cause open wherever the data cannot separate server work from host scheduling.
