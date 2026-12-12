# Architecture & Performance Design

## 1. Crate Structure & Data Flow

The workspace separates wire framing, asset parsing, game rules, and process orchestration into 11 focused crates:

```text
UDP 2302 / 27016 / 2306
   │
   ├──► dayz-query          ── A2S_INFO / A2S_RULES / A2S_PLAYER discovery (UDP 27016)
   └──► dayz-transport      ── Low-level .423 UDP crypto, RSA/XOR key table, ACK/NACK, framing
          │
          ▼
     dayz-session           ── Handshake state machine, reliable/unreliable channels, Steam auth, VoN, BERCon
          │
          ├──► dayz-pbo     ── PBO/EBO archive parsing & .bikey/.bisign signature checks
          ├──► dayz-config  ── serverDZ.cfg, types.xml, events.xml, cfgspawnabletypes, admin lists
          └──► dayz-bootstrap (dayz-server)
                 │             1 ms tick loop, Stage 4/5 coordinator, action dispatcher, HTTP /metrics
                 ├──► dayz-world   ── Wire replication codecs, NetSync, .agr codecs, WRP32 terrain,
                 │                    static P3D doors, Recast/Detour .navmesh, Central Economy, AI
                 └──► dayz-enforce ── Player sim, survival/medical, ballistics/weapon FSM, vehicles,
                                      crafting/base building, anti-cheat validators, script VM, persistence
```

Supporting crates:
- `dayz-platform` — OS abstractions and storage locking helpers
- `dayz-audit` — Archive and content inspection CLI (`dayz-audit`, `dayz-mission-predicate-probe`)
- `dayz-transport-probe` — Diagnostic UDP transport probing binary

---

## 2. Concurrency & Simulation Contracts

- **Deterministic tick integration:** Simulation subsystems integrate at explicit tick boundaries in the authoritative server loop rather than sharing fine-grained locks across entities.
- **Explicit ownership & backpressure:** Network queues, replication history buffers, and async persistence saves are bounded so slow peers cannot cause unbounded memory growth.
- **Spatial filtering (`NetworkBubble`):** Entity creation and updates are filtered per-session by spatial bubble radius and actor priority (`Update0`, `UpdatePosition1`, `Volatile3`, `Backtracking5`) to minimize per-client bandwidth and CPU cost.
- **Demand-paged navigation:** ChernarusPlus Recast/Detour `.navmesh` tiles (`94,249` tiles) are decoded cleanly and queried on demand via A* + funnel smoothing and terrain grounding.

---

## 3. Memory & Benchmarking Principles

- Reuse scratch packet and serialization buffers along hot replication paths instead of reallocating per entity per tick.
- Separate persistent entity/player state (`players.bin`, `world_objects.bin` written atomically with backup rotation) from transient per-tick visibility sets.
- Benchmark changes against repeatable multi-client load scenarios (`scripts/run-perf-benchmark.ps1`, `scripts/run-multiclient-soak.ps1`, `crates/dayz-bootstrap/examples/server_load_bench.rs`) tracking tick p50/p95/p99 latency, deadline misses, and resident memory.
