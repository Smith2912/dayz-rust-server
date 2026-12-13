# Linux operations and simulated QA

## Build and run

Use a current stable Rust toolchain on x86_64 Linux with a C compiler, pkg-config and OpenSSL development headers. Debian and Ubuntu package these as `build-essential pkg-config libssl-dev`. Use Python 3 for the process checks.

```sh
cargo fetch --locked
cargo test --workspace --offline --locked
cargo build --release --offline --locked -p dayz-bootstrap --bin dayz-server -p dayz-query --bin dayz-query-probe
```

To package the binaries and simulated tests on x86_64 Linux, build the benchmark and run the packaging script. It writes `dayz-linux-x86_64.tar.gz` to the Cargo target directory and prints its SHA-256 checksum.

```sh
cargo build --release --offline --locked -p dayz-bootstrap --example server_load_bench
scripts/package-linux.sh
```

The operator supplies the installation, mission files, enabled mods and any native libraries. Use an absolute root with a readable `serverDZ.cfg`, a matching `mpmissions/<template>` directory containing `cfgplayerspawnpoints.xml` and `db/types.xml`, and writable persistence storage. Match file and directory case on Linux. For example, with `template="dayzOffline.enoch"` in the server configuration, start a loopback session with a separate storage directory for this map.

```sh
root=/srv/dayz
target/release/dayz-server run -config="$root/serverDZ.cfg" \
  -port=2302 --query-port=27016 --bind-ip=127.0.0.1 \
  --metrics-bind=127.0.0.1 --metrics-port=9100 \
  --persistence-dir="$root/mpmissions/dayzOffline.enoch/storage_1" "$root"
```

For external clients, use an appropriate bind address and a host that accepts inbound UDP on the game and query ports. Keep metrics private. Use `--steam-auth` with the matching `libsteam_api.so` in the server root and the Steam runtime dependencies available to the Linux loader. Windows uses `steam_api64.dll`. A licensed native BattlEye adapter must implement [the project ABI](dayz_be_adapter.h) and be selected explicitly with an absolute `.so` or `.dll` path. See [auth and discovery](AUTH_AND_DISCOVERY.md) for the requirements for public listing. A missing library or required export fails startup when the feature is requested.

SIGINT and SIGTERM request the normal shutdown path, including persistence flush and worker shutdown. Both signals use the existing `ctrl_c` shutdown reason. Wait for the `dedicated_stopped` JSON record and a successful exit before restarting. The `--duration-seconds` timer also uses this path.

## Map selection

The suffix of the configured mission template selects one terrain per process. Restart with the desired template, mods and storage to change maps. Avoid sharing a profiles storage directory or explicit persistence directory between maps. Out-of-bounds persisted loot is quarantined during restore.

| Mission suffix | Advertised map | Fallback X × Z in meters |
|---|---|---|
| `chernarusplus`, `chernarus` | `chernarusplus` | 15,360 × 15,360 |
| `enoch`, `livonia` | `enoch` | 12,800 × 12,800 |
| `sakhal`, `sakhalin` | `sakhal` | 15,360 × 15,360 |
| Custom name | Lowercase suffix | Supply a readable WRP or `--world-size=WIDTHxDEPTH` |

For a Workshop map use, for example, `template="dayzOffline.island"` and `-mod=@Island`. Enabled client mods, server mods and the server root are searched in that order. Relative mods can also resolve under `!Workshop`. The loader checks loose WRP files and matching members inside PBOs in the root and add-on directories, including the Bliss and Sakhal subdirectories. WRP filenames are matched case-insensitively. Each horizontal dimension comes from the loaded grid. The server rejects a conflicting explicit size.

The startup record includes `world`, `world_size_m` in X/Z order and `terrain_loaded`. For encrypted DLC, unsupported compressed members or a custom map without an accessible heightfield, use the stock fallback or an explicit extent such as `--world-size=24000x4096`. Bounds alone cannot provide height sampling or WRP-derived collision data. Use a supported OPRW32 heightfield for those features. The CLI `check` and `observe` diagnostics still target the pinned Chernarus cohort.

## Repeatable checks

```sh
cargo run --offline --locked -p dayz-transport-probe -- --run-loopback
cargo run --offline --locked -p dayz-transport-probe -- --run-loopback-v6
python3 scripts/linux-smoke.py target/release/dayz-server --peers 120 --seconds 8
cargo test --release --offline --locked -p dayz-bootstrap --test ce_lifecycle eight_hours_at_map_scale -- --ignored
cargo run --release --offline --locked -p dayz-bootstrap --example server_load_bench -- --simulate 120 216000
```

The Linux process test creates temporary, isolated synthetic missions and binds loopback sockets. It checks that startup fails for an unknown map without dimensions, an explicit size that conflicts with the WRP, and a missing Steam library when authentication is requested. It checks the UDP query response, an oversized game datagram, HTTP health, Prometheus metrics, map extents, active synthetic peer count and graceful exits. The duration is per map in wall-clock seconds. The endpoint `/metrics` also responds at `/metrics/prometheus`. Read `/metrics.json` for tick percentiles and operational counters. `dayz_synthetic_peers` is separate from `dayz_players_online`.

The release benchmark advances the simulation at 30 ticks per simulated second. It accepts 2–120 players and 1,000–2,592,000 ticks, with AI and object counts proportional to the player count. It exercises movement, survival, AI, replication and churn. At 120 players the workload includes 500 AI agents and 2,000 objects. It cycles two clients every ten ticks and four objects every tick. Compare early and late latency samples, peak RSS, registry capacity and pending removals in the JSON output. The fields `mean_stage_us` and `slowest_tick_stage_us` break down time spent on the environment and churn, player updates, AI and mission updates, and replication. Timings include waits for scheduled workers. RSS includes the retained timing samples. The benchmark exits nonzero if the expected client, entity, registry slot, spatial grid or AI counts differ, any removals are pending after the final refresh, the last 250 ticks have p99 above 15 ms, or any tick reaches 33,333 µs. Run performance checks on an idle host because unrelated compilation can affect tail latency.

These tests use simulated time and peers. They do not establish retail client compatibility, live Steam or BattlEye approval, real network capacity, or wall-clock stability over multiple hours.

## Recorded simulated results

These release measurements used a shared x86_64 Linux host with a four-CPU quota. Each row covers 216,000 in-process ticks, or two hours of simulation. The long runs preceded the addition of per-stage timers.

| Players | Workload | Wall time | Tick p99 | Slowest tick | Missed deadlines | Result |
|---|---|---:|---:|---:|---:|---|
| 12 | Baseline | 8.6 s | 0.23 ms | 8.55 ms | 0 | Passed |
| 120 | Concurrent builds and tests | 492.1 s | 9.35 ms | 305.01 ms | 156 | Failed maximum tick limit |
| 120 | No concurrent builds | 414.2 s | 6.61 ms | 124.62 ms | 56 | Failed maximum tick limit |

Both 120-player runs ended with 120 clients, 500 AI agents, 2,120 registry entries matched by the spatial grid, and no pending removals after refresh. Each run cycled 43,198 client sessions and 864,000 objects. The peak resident set in the second run was 7,592 KiB. That run still missed 0.026% of tick deadlines. Sustained 30 Hz at 120 players remains unverified. The separate eight-hour economy test passed with 19,382 initial items across 22,500 locations.

The Linux release server also passed four separate eight-second process checks with 120 synthetic peers each. Enoch and Sakhal used stock fallback dimensions. The Workshop fixture loaded a 24,000 × 6,000 m synthetic WRP. The fourth mission used explicit 24,000 × 4,096 m bounds. The checks exercised both signal handlers and scheduled shutdown.

A follow-up 10,000-tick 120-player profile missed two deadlines. Replication averaged 0.81 ms and occupied 61.68 ms of the 64.13 ms slowest tick. The stage timer includes scheduler delays and worker joins. This measurement localizes that stall to replication but cannot distinguish computation from scheduling delays.
