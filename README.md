<p align="center">
  <img src="assets/icon.png" alt="DayZ Rust Dedicated Server Icon" width="128" />
</p>

# DayZ Rust Dedicated Server (`1.30.164484`)

Clean-room Rust server for **DayZ 1.30.164484**. The current alpha is for private playtests on Windows and Linux x86_64. It supports ChernarusPlus, Livonia (Enoch), Sakhal and custom Workshop terrains.

## Test v0.1.0-alpha.5

[Release notes and downloads](https://github.com/Smith2912/dayz-rust-server/releases/tag/v0.1.0-alpha.5) · [SHA-256 checksums](https://github.com/Smith2912/dayz-rust-server/releases/download/v0.1.0-alpha.5/SHA256SUMS.txt) · [Report a test result](https://github.com/Smith2912/dayz-rust-server/issues/new)

| Download | Start here |
|---|---|
| [Windows x86_64 ZIP](https://github.com/Smith2912/dayz-rust-server/releases/download/v0.1.0-alpha.5/dayz-rust-server-v0.1.0-alpha.5-windows-x86_64.zip) | [Start a private server](#quick-start-windows-lan--direct-connect) with your matching Steam DayZ Server installation. |
| [Linux x86_64 tarball](https://github.com/Smith2912/dayz-rust-server/releases/download/v0.1.0-alpha.5/dayz-rust-server-v0.1.0-alpha.5-linux-x86_64.tar.gz) | [Run four simulated missions](#quick-start-on-linux) with Python 3, then try your own mission files. |

**Protect your saves.** Extract into a new folder, use a fresh test profile and keep a separate persistence directory for each map. Back up existing data before experimenting. Both bundles include the server and a query probe. You supply game assets and any licensed libraries for retail play.

**Known limits.** Live retail Linux Steam joins, licensed BattlEye integration, heavy Workshop mod packs, and some retail terrain features still need live playtesting. In simulated stress testing, both the 12-player and 120-player two-hour soaks now pass with **0 missed 30 Hz tick deadlines across 3 consecutive runs (~0.30 ms/tick, < 1% of the 33.3 ms tick budget)**, and the eight-hour Central Economy test passes. See [Performance & Benchmarks](#performance--benchmarks) below before sizing a server.

## Quick start on Linux

The archive targets Ubuntu 24.04 x86_64 with glibc and OpenSSL 3. In the download directory, compare the hash with the Linux entry in the release checksums, then run the smoke test.

```sh
sha256sum dayz-rust-server-v0.1.0-alpha.5-linux-x86_64.tar.gz
tar -xzf dayz-rust-server-v0.1.0-alpha.5-linux-x86_64.tar.gz
cd dayz-linux-x86_64
python3 scripts/linux-smoke.py ./dayz-server
```

Expect four JSON lines for Enoch, Sakhal, a Workshop fixture and a custom map with explicit bounds (plus a connected loopback transfer line when `cc` is installed). The script creates temporary missions, checks loopback UDP and metrics, and stops each server. It requires no game files. For a real mission, follow [Linux operations and map selection](docs/LINUX_AND_SOAK.md) and use `./dayz-server` in place of `target/release/dayz-server`.

## Quick Start (Windows LAN / Direct Connect)

Install **DayZ Server 1.30.164484** through Steam. In PowerShell, compare the ZIP hash with the Windows entry in the release checksums. Extract the archive and start a local test using the bundled launcher. Adjust `-ServerRoot` if Steam uses a different library.

```powershell
$zip = '.\dayz-rust-server-v0.1.0-alpha.5-windows-x86_64.zip'
Get-FileHash $zip -Algorithm SHA256
Expand-Archive -LiteralPath $zip -DestinationPath .\dayz-alpha5
Set-Location .\dayz-alpha5
Copy-Item .\serverDZ.sample.cfg .\serverDZ.cfg
powershell -NoProfile -ExecutionPolicy Bypass -File .\start-rust-dayz-server.ps1 `
  -ServerRoot "C:\Program Files (x86)\Steam\steamapps\common\DayZServer" `
  -ConfigPath "$PWD\serverDZ.cfg" -BindIp 127.0.0.1 -MaxRestarts 1
```

In a second PowerShell window in the extracted folder, run `.\dayz-query-probe.exe 127.0.0.1:27016`. For the default private test, start the matching DayZ Launcher with BattlEye disabled and use **Direct Connect** at `127.0.0.1:2302`. For another machine on a trusted LAN, bind to the host's LAN IPv4 address and connect to that address instead. Allow inbound UDP on game port 2302 and query port 27016 for that LAN. See [authentication and discovery](docs/AUTH_AND_DISCOVERY.md) before enabling a public listing.

## What to test

1. Check map selection and spawn locations. Report missing heights or collision along with the startup fields `world`, `world_size_m` and `terrain_loaded`.
2. Join with two clients. Compare movement and voice, open a gate, park a vehicle with cargo and reconnect after a restart. See the [world](docs/WORLD_COLLISION.md), [vehicle](docs/VEHICLES.md) and [wildlife](docs/CREATURE_PLAYTEST.md) checklists.
3. [Open an issue](https://github.com/Smith2912/dayz-rust-server/issues/new) with the tag, OS, map, mods, player count, steps, expected result and observed result. Redact credentials and player identifiers. Report security problems through the [security policy](SECURITY.md).

## Performance & Benchmarks

Think of a DayZ server as a **30 Hz heartbeat**: it has **33.3 milliseconds** (`33,333 µs`) to process movement, AI, vehicles, and network updates for every tick before players start feeling lag, desync, or rubber-banding.

All numbers below were measured on the exact same modest **2-vCPU 2.30 GHz Intel Xeon Linux VM** (`opt-level = 3`, `lto = "fat"`), simulating **2 full hours of gameplay (`216,000` ticks)** with **120 players, 500 infected AI, and 2,000 world objects** while constantly connecting/disconnecting players (`43,198` swaps) and spawning/despawning objects (`864,000` swaps).

### 120-Player, 2-Hour Simulated Soak (`v0.1.0-alpha.3` → `v0.1.0-alpha.4`)

| What was measured | Before (`alpha.3`) | After (`alpha.4`) | What it means |
|---|---:|---:|---|
| **Time to run 2 simulated hours** (`216,000` ticks) | `7m 28s` (`448.3 s`) | **`66 s`** default / **`58 s`** buffer-reuse | **6.8×–7.7× faster** overall server loop |
| **Average tick time** (`33.3 ms` budget) | `2.07 ms` (`6.2%` of frame) | **`0.31 ms`** default / **`0.27 ms`** reuse (`< 1%`) | **>99% of every frame stays free** for real-world gameplay & mods |
| **99% of ticks finish under (`p99`)** | `3.71 ms` | **`0.44–0.54 ms`** | **~7.8× smoother** frame consistency |
| **Slowest single tick (`max`)** | `20.57 ms` *(58–305 ms on earlier quota host)* | **`4.39–5.56 ms`** *(isolated VM preemption)* | **3.7× lower** worst-case spike — plenty of margin below `33.3 ms` |
| **Missed 30 Hz deadlines** | `56` *(earlier 4-CPU quota host)* | **`0 / 216,000`** *(across 3 runs)* | **Zero lag spikes / dropped ticks** |
| **OS / kernel scheduling overhead** | `58.1 s` | **`0.016 s`** | **3,600×+ less** OS wait & context-switch churn |
| **Peak memory (RAM)** | `7.7 MiB` | **`7.5–7.6 MiB`** | Flat memory footprint over 2 simulated hours |
| **12-player 2-hour control** | `20.15 s` (`0.093 ms/tick`) | **`2.26 s`** (`0.010 ms/tick`) | **8.9× faster** |

### Where the Speedups Come From (Subsystem Benchmarks)

| Server System | Before | After | Speedup | Plain-English Summary |
|---|---:|---:|---:|---|
| **World replication** *(120 players)* | `0.69 ms` | **`0.070 ms`** *(default)* / **`0.036 ms`** *(reuse)* | **10×–19× faster** | Work-gated threading, O(1) refcounted deletions, Structure-of-Arrays spatial grid & zero-alloc steady-state packet reuse |
| **240-player creature sync `p99`** | `9.73 ms` | **`0.96 ms`** | **10.1× lower** | Epoch-stamped bubble refreshes + per-worker `Create*` cache |
| **240-player remote player sync** | `5.56 ms` | **`0.84 ms`** | **6.6× faster** | Stack-packed wire codecs, bit-reservoir writer & zero redundant scans |
| **Infected AI** *(500 AI, 120 players)* | `1.18 ms` | **`0.20 ms`** | **5.8× faster** | 64×64 bitmask player grid, triangle-inequality pruning & 1D sweep crowd separation |
| **Vehicles** *(60-vehicle mixed bench)* | `435 ns` parked / `929 ns` driving+2 | **`~42 ns`** parked / **`424 ns`** driving+2 | **10–11×** parked / **2.2×** driving | Settled parked cars check **1** probe instead of **15**; swept collision broadphase & dirty-digest saves |
| **Enforce mod script hooks** | `1,423 ns/op` | **`105 ns/op`** | **13.5× faster** | Compile-time straight-line hook plans & flat register stacks (~9.5M hooks/sec) |
| **Combat line-of-sight** | `5.37 µs` | **`1.43 µs`** | **3.75× faster** | Direct DDA grid ray traversal with zero temporary allocations |
| **Proximity voice relay (VoN)** *(240p)* | `1,147 ns/op` | **`467 ns/op`** | **2.45× faster** | AVX + branchless SoA audio distance routing (~2.14M routes/sec) |
| **BattlEye RCON** *(`1 KB` packets)* | `3.36 / 3.58 µs` | **`0.78 / 0.76 µs`** | **4.3×–4.7× faster** | Slicing-by-8 CRC-32 & single-copy framing |
| **Network crypto** *(Windows & Linux)* | Per-packet FFI/alloc | **Zero-alloc AES-NI / SHA-NI** | — | Hardware-accelerated AES-CTR & precomputed-midstate HMAC-SHA256 + O(1) bitset retransmit pool |

### What these benchmarks measure (and don't cover yet)

- **What's tested**: Automated in-process simulations of movement, survival, AI, vehicles, Enforce scripting, replication churn, an 8-hour 19,382-item economy run, and loopback encrypted UDP sessions with ACK queue drainage.
- **What still needs real-world testing**: Full retail Chernarus/Livonia/Sakhal object counts, large player-built bases, complex third-party Workshop mod packs, and real-world internet jitter/packet loss — all of which add workload on top of this core.

Want to test it yourself? Run the bundled benchmark or Linux smoke suite from the release folder (or source build):

```sh
./server_load_bench --simulate 120 216000
python3 scripts/linux-smoke.py ./dayz-server --peers 120 --seconds 8
```

## Build from source

Use stable Rust with the 2024 edition. Linux build dependencies are listed in the [operations guide](docs/LINUX_AND_SOAK.md#build-and-run). Prebuilt archives work without Rust.

```sh
cargo fetch --locked
cargo test --workspace --offline --locked
cargo build --release --offline --locked -p dayz-bootstrap --bin dayz-server -p dayz-query --bin dayz-query-probe
```

The workspace automated test suite (`cargo test --workspace --offline --locked`) passed **1,323** tests across **77** test suites with **77** ignored (asset/live-root tests). [CI](.github/workflows/ci.yml) also checks Windows and the optional native Bullet collision backend. For the Windows source checkout, see [LAN playtest scripts](scripts/README.md).

---

## Architecture & Workspace Crates

| Crate | Purpose |
|---|---|
| `crates/dayz-bootstrap` | Dedicated server binary (`dayz-server`), CLI parsing, stage4/stage5 gameplay runtime, 338-action dispatcher, configurable tick loop, and `/metrics` HTTP endpoint |
| `crates/dayz-world` | `.423` wire codec, replication messages, NetSync encoders, `.agr` animation codecs, WRP32 terrain heightfield, static P3D doors/buildings, demand-paged Recast/Detour `.navmesh` loader & A* pathing, Central Economy (`ce_mapgroups`), spatial bubble, and creature AI |
| `crates/dayz-session` | Session handshake (`START`/`START2`, `clientState 0..10`), reliable/unreliable channel framing & CRC-32, Steam GameServer auth (`steam_api64.dll` or `libsteam_api.so`), VoN relay, and BattlEye RCON (`UDP 2306`) |
| `crates/dayz-transport` | Low-level `.423` UDP transport, RSA key exchange, XOR/key-table crypto, ACK/NACK bitmasks, and packet framing/split/reassembly |
| `crates/dayz-enforce` | Player simulation, survival/metabolism/diseases, combat/ballistics/weapon FSM, crafting/fireplaces/base building, vehicles, anti-cheat validators, sandboxed Enforce script VM (preprocessor/AST/OOP/generics/stdlib) & `@CF`/`@VPPAdminTools` RPC routers, async binary persistence (`players.bin`, `world_objects.bin`), and vanilla SQLite `players.db` / CE `types.bin` & `vehicles.bin` parity |
| `crates/dayz-config` | Parsers for `serverDZ.cfg`, `types.xml`, `events.xml`, `cfgspawnabletypes.xml`, `cfgplayerspawnpoints.xml`, `cfgeconomycore.xml`, `cfgweather.xml`, `*_territories.xml`, and admin/ban/whitelist files |
| `crates/dayz-pbo` | PBO/EBO archive reader, LZSS decompression, and `.bikey`/`.bisign` v2/v3 RSA signature verification (`verifySignatures=2`) |
| `crates/dayz-query` | UDP `27016` `A2S_INFO`, `A2S_RULES`, and `A2S_PLAYER` implementation for DayZ Launcher and Steam server browser discovery |
| `crates/dayz-audit` | Archive and content inspection/verification utilities |
| `crates/dayz-platform` | OS/platform helpers and storage/cache locking primitives |
| `crates/dayz-transport-probe` | Diagnostic UDP transport probing binary |

---

## In-Depth Project Progress Checklist

> **Legend:**
> - ✅ **`DONE`** — Implemented and verified by automated tests and/or live retail client playtesting.
> - 🟡 **`PARTIAL / PLAYTEST`** — Core code or wire codecs implemented, pending live retail playtest sign-off or remaining edge-case parity.
> - ⏳ **`TODO`** — Not yet implemented or major system still required for full vanilla parity.

### Progress Overview

| # | Area | Status | Notes |
|---:|---|---|---|
| 1 | Transport, Framing, Crypto & Session Handshake | 🟡 Retail checks pending | IPv4 and IPv6, Extended-ACK, and login queue updates tested over UDP. [Verification guide](docs/TRANSPORT.md) |
| 2 | Auth, PBO Signatures, Query & Anti-Cheat | 🟡 External verification pending | LAN and direct connect supported. [Steam public listing and BattlEye adapter setup](docs/AUTH_AND_DISCOVERY.md) |
| 3 | Wire Protocol, Replication & Spatial Bubble | 🟡 Retail checks pending | Complete `1.30.164484` ID tables, NetSync/animations (`EnableAutoAnimInstUpdateOnHandsChange`, dead player corpses), movement batches, ground `BaseRadio`/`PASBroadcaster` (`254..=256`, `RD01` battery persistence), and VoN single-delivery UDP vs game-channel fallback tests. [Wire coverage and remaining checks](docs/WIRE_PROTOCOL.md) |
| 4 | World, Terrain, Static Doors & NavMesh | 🟡 Retail verification pending | WRP32, multi-wing gates, dynamic `_DE` building doors, unmapped static multi-door fallback & failure logging, restart tests, Detour and static triangle collision with optional Bullet. [Coverage and checks](docs/WORLD_COLLISION.md) |
| 5 | Central Economy (CE), Dynamic Events & Weather | 🟡 Retail verification pending | Startup loot and weather sync live. Mission-driven events and eight hours of simulated CE turnover tested |
| 6 | Player Movement, Inventory, Actions & Survival | 🟡 Retail checks pending | Smooth movement recovery (`NaN`/`Inf` immediate kick, no tick-1 `RejectedDisconnect` freeze), `UndergroundStash` nested cargo (`CT01`+`NC01`) & post-restart `ActionDigOutStash`, `spawn_product` metadata (`quantity`, `wetness`, `FoodStageType::Raw`, `register_ground_item`), skinning player corpse cleanup, drop orientation, and thrown items implemented. [Playtest checklist](docs/PLAYER_PLAYTEST.md) |
| 7 | Combat, Firearms, Weapon FSM & Explosives | 🟡 Needs Live Playtest | Server-side external-mag bolt/pump cycling (`CR527`, `CZ550`, `SSG82`, `Pioneer`, `SV98`), `ActionLoadMagazine(152)`, `ActionEmptyMagazine(153)`, `ActionUnpackBox(172)`, `FirearmAction(311..=321)`, `Mag_Bizon_64Rnd`/`Mag_Pioneer_5Rnd`, proximity traps (`BearTrap`, `LandMineTrap`, `TripwireTrap` w/ 2.5s grace & `world_store` persistence), disarm/remote detonator (`41, 42, 58, 60, 61, 235`), and PvP `relative_hit_dir_deg` tested; live 2-client retail playtest pending. |
| 8 | Infected AI & Wildlife | 🟡 Server implemented, retail checks pending | Directional detection, stance-aware melee LOS (wall/0.9m low-cover core rays & clamp guards), distractions, vaulting, crawling, six wildlife species, hunting, carcass `spawn_product` metadata, and player-corpse skinning cleanup. [Verification guide](docs/CREATURE_PLAYTEST.md) |
| 9 | Crafting, Fireplaces, Base Building & Horticulture | 🟡 Server rules and partial retail coverage | Installed recipe lookup, deployed `Tent` cargo persistence (`BB01`+`MAT1`+`CT01`/`NC01`), indoor fireplaces/ovens (`19..=23`) on static WRP buildings, base actions (`199, 200, 201, 288, 289, 290`), Watchtower upper levels (`level_1_*..level_3_*`), and plot persistence tested; live 2-client check pending. [Verification checklist](docs/CRAFTING_PLAYTEST.md) |
| 10 | Vehicles (Cars, Trucks, Motorbikes & Boats) | 🟡 Retail checks pending | Server driving, suspension, collision damage, crash/ejection shock unconsciousness & engine shutoff, `VehicleRepair` NetSync broadcast & targeted wheel/part repair, and persistent cargo implemented. [Vehicle tests and playtest](docs/VEHICLES.md) |
| 11 | Persistence, Modding & Enforce Scripting | ✅ Done (Automated E2E) | Full sandboxed Enforce VM (preprocessor/OOP/generics/`init.c`), PBO script loader, `@CF`/`@VPPAdminTools` RPCs & `sigVer=2` E2E, plus vanilla SQLite `players.db` / CE `types.bin` & `vehicles.bin` parity + `import-vanilla`/`export-vanilla` CLI; optional live retail `DayZ_x64.exe` loopback smoke-test runs on Windows via `scripts/run-stage12-modded-loopback.ps1` |
| 12 | Ops, Multi-Map, Linux Port & QA / Soak | Linux and Windows · simulated QA | [Map setup, metrics and soak testing](docs/LINUX_AND_SOAK.md) |

---

### 1. Transport, Framing, Crypto & Session Handshake
- ✅ **DONE** — `.423` UDP transport, RSA key exchange, XOR/key-table packet encryption, ACK/NACK bitmasks, and MTU coalescing (`dayz-transport`)
- ✅ **DONE** — Session handshake `START`/`START2`, `clientState 0..10` progression, reconnect handling, and per-generation session retirement (`dayz-session`)
- ✅ **DONE** — Reliable-channel ACK window tracking, ordered/split packet reassembly, and frame CRC-32 checksum slot zeroing on batch sends and retransmits
- ✅ **DONE** — Dead-player `BacktrackingStateDayZPlayer(54)` and `client_sim_ready` suppression preventing client CTD
- ✅ **TESTED** — Windows IPv4 and IPv6 UDP send, receive, session routing and encrypted handshake. Select the game and query address family with `--bind-ip`.
- ✅ **TESTED** — Extended-ACK (`0xb18ac212`) variable-length bitmaps, bandwidth feedback, selective retransmission and both clean-room wire examples.
- ✅ **TESTED** — FIFO login positions, concurrent authentication limits, retry after blocked sends and same-endpoint reconnects. Encrypted loopback tests recovered all 1,536 deliberately dropped frames across both address families.
- 🟡 **RETAIL PLAYTEST** — Verify IPv6 client joins, queue display, and sustained packet loss with retail clients. See [transport verification](docs/TRANSPORT.md).

### 2. Authentication, PBO Signatures, Query & Anti-Cheat
- ✅ **DONE** — Steam GameServer ticket verification, Family Sharing owner ban checks and revocation of previously approved tickets
- ✅ **DONE** — PBO/EBO archive parsing, LZSS decompression, and `.bikey`/`.bisign` v2/v3 RSA signature verification (`verifySignatures=2`). Required catalog and key failures stop startup.
- ✅ **DONE** — UDP `27016` `A2S_INFO`, `A2S_RULES`, and `A2S_PLAYER` matching DayZ Launcher `1.30.164484` (`shard<id>` prefix, shared Steam query-port handling, BattlEye tag omitted when disabled)
- ✅ **DONE** — BattlEye RCON (`UDP 2306`) BERCon v2 protocol with IP-based lockout and UTF-8 safe response chunking
- ✅ **DONE** — Server-side anti-cheat sanity checks (inventory validator wired to `INPUT_UDT_INVENTORY`, ladder proximity, speed/reach bounds)
- 🟡 **VENDOR INTEGRATION** — The optional `--battleye-adapter` host handles registration, game messages, approval deadlines, kicks and shutdown. A licensed adapter, vendor framing validation and protected retail playtest are still required.
- 🟡 **LIVE CHECK** — `--steam-public` enables Steamworks master registration, SDK heartbeats and shared query-port traffic after logon. [Multi-region Community browser verification](docs/AUTH_AND_DISCOVERY.md#acceptance-checks) remains pending.

### 3. Wire Protocol, Replication & Spatial Bubble
- ✅ **DONE** — `.423` wire primitives (ULEB128, zigzag `i32`, 7-bit presence masks, quantized vectors/matrices/quats, `RString`, `ParamsWriter`/`QStreamWriter`)
- ✅ **DONE** — `1.30.164484` registration metadata for all 155 client and 153 server IDs, including stream routing, field counts, `EnableAutoAnimInstUpdateOnHandsChange` (bit 1351), `Barrel_ColorBase` NetSync, and subclass-matched `UpdateWeapon`/`UpdateMagazine`/`UpdateItemRadio` encoders. Typed attachment and helicopter codecs handle the shifted IDs in single messages and batches.
- ✅ **DONE** — Catalogs for `ERPCs` (−4 through 112), `SJ_*` (0 through 26) and `INPUT_UDT_*` (1 through 17), plus the 338-action table
- ✅ **DONE** — Retail NetSync `[Bools | Ints | Floats]` alignment across `ZombieBase` and item, vehicle and building encoders
- ✅ **DONE** — Spatial bubble actor priority, controlled-object exclusion, immediate refresh on radius or control changes and cancellation of deferred creates
- ✅ **DONE** — `UpdateNetworkInputActions(9)` supports 1–64 timestamped on-foot moves and a bit-packed transport snapshot with optional rotation and network ID prefix. Repeated input ticks are processed once.
- ✅ **DONE** — UDP loopback tests for proximity, tuned radio and raised megaphone delivery, ground `BaseRadio`/`PASBroadcaster` (`254..=256`, `RD01` battery/drop/drain persistence), VoN single-delivery UDP relay with game-channel fallback only when raw UDP is unavailable/fails, and relay tests for quota and listener filtering
- 🟡 **PARTIAL / PLAYTEST** — Unverified field layouts, RPC behaviors, controller deltas and older transport history remain open. Retail audio playback and device tuning need a [multi-client playtest](docs/WIRE_PROTOCOL.md#retail-checks).

### 4. World, Terrain, Static Buildings/Doors & NavMesh
- ✅ **DONE** — Retail WRP32 terrain heightfield bilinear interpolation (`dayz-world`)
- ✅ **DONE** — Demand-paged Recast/Detour `.navmesh` loading, A* and funnel pathfinding, surface movement, terrain grounding and dynamic door blocking
- ✅ **TESTED** — Static component resolution, multiple gate leaves, dynamic `_DE` building doors (`Land_Container_1Bo_DE` / `Land_Train_Wagon_Box_DE`), static multi-door fallback without ViewGeo/anchors, and independent animation sources. The server routes `InteractBuilding(100)` across static and model-backed dynamic buildings, sends `UpdateBuilding(99)` on entry to the replication radius, and logs door failures independently of toggle count.
- ✅ **TESTED** — Door flags and positions for both open and closed portals survive two storage restarts. Older `DR01` and `DR02` records remain readable.
- ✅ **TESTED** — Rust and optional Bullet raycasts and movement sweeps against synthetic ODOL geometry, including doorless structures, trees, rocks, ladders and transformed proxies
- 🟡 **RETAIL PLAYTEST** — Verify model coverage, gate animations, movement and navigation across restarts on retail ChernarusPlus. See [collision setup, limits and verification](docs/WORLD_COLLISION.md).

### 5. Central Economy (CE) Loot, Dynamic Events & Weather
- ✅ **DONE** — Vanilla XML parsers (`serverDZ.cfg`, `types.xml`, `events.xml`, `cfgspawnabletypes.xml`, `cfgplayerspawnpoints.xml`, `cfgeconomycore.xml`, `cfgweather.xml`, `*_territories.xml`, `mapgrouppos.xml`, `mapgroupproto.xml`)
- ✅ **DONE** — Startup CE loot placement from retail `mapgrouppos`/`mapgroupproto` + `types.xml` (`~19,382` world objects) with `cfgspawnabletypes` attachment/cargo slots and infected loot
- ✅ **DONE** — CE restock/cleanup/safe-radius logic and dynamic event scheduler
- ✅ **DONE** — Weather and server time synchronization (`Weather*` messages, `cfgweather.xml`)
- ✅ **DONE** — Load vanilla limits and user lists, environment territories, event positions and groups, global variables and gameplay data. Merge partial types, events, spawnable types and globals in `cfgeconomycore.xml` order.
- ✅ **DONE** — Apply quantity ranges for tracked classes, spawn damage, outdoor rain and drying. Persist item wetness. Clean up expired loot and nested cargo while preserving claimed items.
- ✅ **DONE** — Schedule helicopter crashes with `deloot="1"` loot, convoys, trains and police cars. Apply static contamination, timed artillery warnings, gas exposure, underground shelter and safe login positions.
- ✅ **TESTED** — Eight simulated hours at 19,382 items with 58,551 expirations and 58,551 replacements. See [Central Economy tests and LAN playtest](docs/CENTRAL_ECONOMY.md).
- 🟡 **RETAIL PLAYTEST** — Verify multi-hour turnover with connected players, item quantity and condition display, wetness, event placement and audiovisual effects. Wetness currently runs server-side. Retail effect and timing parity remain unverified.

### 6. Player Movement, Inventory, Actions & Survival/Medical
- ✅ **DONE** — Authoritative on-foot movement validation (`UpdateNetworkInputActions` & `UpdateDayZPlayer` smooth clamp recovery without tick-1 `RejectedDisconnect` freeze, immediate `NaN`/`Inf` disconnect), 1 ms tick loop, terrain height tracking, and single-batch fall damage
- ✅ **DONE** — Default vanilla starting loadout, `CreateLocation` (`Ground`, `Attachment`, `Cargo`, `Hands`, `ProxyCargo`), ground-to-hands/inventory manipulation, drop orientation (`loot_orientation_matrix` / `tick_throws`), thrown-item pickup, and stack split/combine
- ✅ **DONE** — Core interactions working server-side: doors (static/dynamic `_DE`/multi-door fallback + persistent failure logging), water pumps, eat/drink, bandaging, opening canned food, roadflare toggle, `UndergroundStash` nested cargo (`CT01`+`NC01`) & post-restart `ActionDigOutStash`, `spawn_product` metadata (`quantity`, `wetness`, `FoodStageType::Raw`, `register_ground_item`), and player-corpse skinning cleanup
- ✅ **DONE** — Core vitals and HUD sync (`ERPC_SYNC_DISPLAY_STATUS`): health, blood, shock, stamina, hunger/thirst, temperature, bleeding, and broken legs
- ✅ **DONE** — Medical/disease state machine structs (`6` diseases, symptoms, stomach digestion, unconsciousness, restraints, blood/IVs)
- 🟡 **PARTIAL / PLAYTEST** — Pond drinking and filling, liquid transfers and purification, tent deployment and packing, hunting traps, gathering, fishing, gardening, NVGs, skinning and burial have server handlers and automated tests. Verify action payloads, timing and visible state on live 2-client retail sessions.
- 🟡 **PARTIAL / PLAYTEST** — Target treatment and feeding recheck reach before applying effects. Blood collection records donor type through IV crafting and transfusion. Disease exposure, garment wetness, insulation, wear, fracture speed limits and shock recovery have server rules. Retail rates and symptom presentation need comparison.
- 🟡 **PARTIAL / PLAYTEST** — Swimming, breath loss and recovery, thrown item arcs, ladder bounds and obstacle vault costs use terrain and classified WRP placements. Coverage depends on map records and approximate model bounds. See the [two-client verification checklist](docs/PLAYER_PLAYTEST.md).

### 7. Combat, Firearms, Weapon FSM & Explosives
- ✅ **DONE** — Melee combat (`INPUT_UDT_MELEE_TARGET`, `Combat.agf` hits, stagger, reach & front-hemisphere checks)
- ✅ **DONE** — Armor profile integration, ballistic solver, `CreateWeapon(43)` FSM, `FireWeapon(29)`, `ShotEventBatch(111)`, `ImpactEffects(26..28)` wire parity, and PvP `relative_hit_dir_deg` directional damage sync
- ✅ **DONE** — Server-side shot matching, per-shot hit limits, ammunition accounting, external-mag bolt/pump cycling (`CR527`, `CZ550`, `SSG82`, `Pioneer`, `SV98`), `ActionLoadMagazine(152)`, `ActionEmptyMagazine(153)` with overflow-to-ground, `ActionUnpackBox(172)`, `FirearmAction(311..=321)`, `Mag_Bizon_64Rnd`/`Mag_Pioneer_5Rnd`, and magazine attachment persistence with regression tests
- ✅ **TESTED** — Proximity combat traps (`BearTrap`, `LandMineTrap`, `TripwireTrap` with 2.5s arming grace, player+creature eligibility, and `world_store` persistence) plus disarm and remote detonator actions (`41, 42, 58, 60, 61, 235`), cleanly separated from animal snares
- 🟡 **PARTIAL / PLAYTEST** — Live 2-client retail firearm playtest (shooting, chambering, magazine load/detach/swap, jamming, optics, recoil, bullet drop, penetration, and PvP hit registration)
- 🟡 **PARTIAL / PLAYTEST** — Live 2-client retail playtest of thrown grenades/explosives, landmines/bear traps/tripwires, and crouch/prone bone-accurate hitboxes

### 8. Infected AI & Wildlife
- ✅ **DONE** — Retail `infected.agr` `initialState` + `updateState` byte-for-byte replication (`MovementSpeed`, `MovementDirection`, `VariationsStance`, `IdleState`, `TurnDir`, `CMD_ATTACK/HIT/DEATH/TURN`)
- ✅ **DONE** — `ZombieBase::scriptSynchronization` (`m_MindState` audio/aggro sync), navmesh A* pathing, door/wall LOS, EMA speed smoothing, per-session LOD cadence, and unreliable routine animation updates
- ✅ **DONE** — Live playtest verified smooth infected movement (no stutter/jitter) and crash-free death/respawn flow
- ✅ **TESTED** — Infected melee checks facing and reach at swing start (±55°, 1.45 m) and impact (±65°, 1.65 m), stance-aware LOS height (`1.2 m` erect, `0.8 m` crouch + `0.5 m` core, `0.35 m` prone + `0.25 m` core) against walls/0.9m low cover, and movement-clamp divergence guards.
- ✅ **IMPLEMENTED** — Infected vault mapped low obstacles with `CMD_VAULT` and crawl after leg damage with `CMD_CRAWL`. Stance, directional sight and hearing, last known positions, thrown items, vehicle sounds and smoke influence pursuit.
- ✅ **IMPLEMENTED** — Wolf, bear, deer, boar, hare and hen use species-specific animation updates for movement, turns, alertness, injury and stopping. Wildlife deaths create lootable carcasses. Timed skinning releases remaining cargo, registers `spawn_product` metadata (`quantity`, `wetness`, `FoodStageType::Raw`, ground registry), and prunes skinned player corpses (`dead_player_corpses`).
- 🟡 **RETAIL PLAYTEST** — Recheck melee, traversal, stealth, wildlife animation, hunting and inventory behavior with two retail clients. See the [automated checks and LAN scenarios](docs/CREATURE_PLAYTEST.md).

### 9. Crafting, Fireplaces/Cooking, Base Building & Horticulture
- ✅ **DONE** — Validate ingredients, quantity, condition and reach. Reject unknown recipe IDs and reserve outputs before consuming inputs.
- ✅ **DONE** — Track fire energy, weather, heat and drying, roasting and cookware; support indoor fireplaces/ovens (`19..=23`) on static WRP buildings; save food stages on tracked ground items and in player inventories; replay fireplace and structure NetSync on entry.
- ✅ **DONE** — Deploy kits, charge attached materials, check part dependencies, credit salvage, support base actions (`199, 200, 201, 288, 289, 290`) and Watchtower upper levels (`level_1_*..level_3_*`), and save gate, lock, and deployed `Tent` cargo (`BB01`+`MAT1`+`CT01`/`NC01`) across restarts. Grow nine-slot plots with water, rain, fertilizer and treatment across restarts.
- 🟡 **PARTIAL** — Resolve installed recipe IDs and execute built-in and supported literal recipes. Custom script effects, remaining recipes, and client food-stage and plant updates remain open.
- 🟡 **RETAIL PLAYTEST** — Verify recipe coverage, indoor fireplaces, fire and smoke effects, construction costs, lock interactions, tent packing/cargo persistence and harvest with two retail clients. See the [crafting and camp checklist](docs/CRAFTING_PLAYTEST.md).

### 10. Vehicles (Cars, Trucks, Motorbikes & Boats)
- ✅ **DONE** — Simulate wheel contact, damped suspension, traction, braking, automatic and manual gears, motorbike lean, boat flotation, grounding and deep-water engine stalls.
- ✅ **DONE** — Check vehicle movement against terrain, mapped obstacles and other vehicle footprints. Apply impact damage and shock, eject crew on severe impacts, sync crash/ejection unconsciousness & engine shutoff, and synchronize seats and player positions.
- ✅ **DONE** — Equip mission-configured parts, broadcast `VehicleRepair` NetSync & targeted wheel/part repair, transfer measured fuel, coolant and oil, and restore vehicle state, installed parts and nested trunk cargo across restarts.
- 🟡 **RETAIL PLAYTEST** — Verify controls, seat animations, installed parts, repairs, refueling, cargo, handling and collision behavior with two retail clients. Collision geometry and handling are approximations. See [vehicle tests and playtest](docs/VEHICLES.md).

### 11. Persistence, Modding & Enforce Scripting
- ✅ **DONE** — Async atomic binary persistence (`players.bin`, `world_objects.bin`, container cargo, rolling backups, `storageAutoFix`)
- ✅ **DONE** — Returning-player inventory and state restoration across reconnects
- ✅ **DONE** — Sandboxed Steam Workshop `.c` Enforce script VM & PBO script loader (preprocessor `#ifdef`/`#define`/`#include`, `enum`/`typedef`/`proto`/`native`, full OOP/inheritance/`modded class`/fields/methods/generics, `foreach`/`switch`, `array<T>`/`map<K,V>`/`set<T>`/`Param1`..`Param4`, `CastTo`, `CallQueue.CallLater`, `GetRPCManager().AddRPC`, and full custom `init.c` / `CreateCustomMission` runtime) + `@CF` / `@VPPAdminTools` RPC routers and symlinked Workshop mod scanning (`-noFilePatching` enforced)
- ✅ **DONE** — Automated matched-PBO `@CF` + `@VPPAdminTools` loopback verification (`verifySignatures=2` real RSA-1024 `.bikey`/`.bisign` pass & tamper/untrusted rejection, PBO `.c` + `#include` execution, `@CF`/`@VPPAdminTools` RPC allow/deny + admin actions, and persistence round-trips); optional live retail `DayZ_x64.exe` loopback smoke-testing runs on Windows via `scripts/run-stage12-modded-loopback.ps1`
- ✅ **DONE** — Vanilla SQLite `players.db` (pure-Rust SQLite 3 reader/writer verified with `sqlite3` `PRAGMA integrity_check;`) and CE `types.bin` / `vehicles.bin` storage format parity + bidirectional `dayz-server import-vanilla` / `export-vanilla` migration CLI

### 12. Operations, Multi-Map, Linux Port & QA / Soak Testing
- ✅ **DONE** — Vanilla-compatible CLI flags (`-config`, `-port`, `-profiles`, `-mod`, `-dologs`, `-adminlog`, `-netlog`), ban/whitelist enforcement, timed shutdown scheduler, and Prometheus `/metrics`
- ✅ **TESTED** — Full Windows workspace test suite (`cargo test --workspace --offline --locked`) passed (`1,323 passed, 0 failed, 77 ignored` across `77` suites). [CI](.github/workflows/ci.yml) targets Windows and Linux and runs four synthetic missions on Linux.
- ✅ **IMPLEMENTED** — Livonia/Enoch, Sakhal/Sakhalin and Workshop map selection, with independent X and Z bounds from WRP data or configured dimensions.
- ✅ **IMPLEMENTED** — Linux x86_64 UDP, OpenSSL transport, native library loading and graceful SIGINT/SIGTERM shutdown. Live Steam authentication and licensed adapter integration on Linux remain unverified.
- **SIMULATED QA** — [Results and commands](docs/LINUX_AND_SOAK.md#recorded-simulated-results) · [Performance & Benchmarks](#performance--benchmarks). Both the 12-player and 120-player two-hour soaks passed with **0 missed 30 Hz deadlines** across three runs (`~0.30 ms/tick`), alongside the eight-hour economy test and connected-session loopback transfer check.
- ✅ **DONE** — [Release workflow](.github/workflows/release.yml) builds, tests and packages Windows and Linux x86_64 archives with SHA-256 checksums.

---

## Immediate Next Priorities

1. **Multi-client retail load & mod playtesting** — Validate sustained real-world 2-client retail playtests with full map assets, vehicles, bases, ground radios/VoN, and Workshop mod packs on top of the optimized 30 Hz core.
2. **Infected Melee, Stance LOS & Proximity Trap Retail Check:** Confirm tightened `1.45m`/`1.65m` melee cone, crouch/prone low-cover LOS, and live `BearTrap`/`LandMineTrap`/`TripwireTrap` visual/audio feedback in 2-client combat.
3. **Firearms, Magazines & Vehicles 2-Client Playtesting:** Validate bolt/pump cycling (`CR527`, `CZ550`, `SSG82`, `Pioneer`, `SV98`), magazine load/empty/box unpack, vehicle repair NetSync, crash unconsciousness, and PvP hit direction indicators with live retail clients.
4. **Remaining Actions, Doors, Stashes & Camp Systems:** Verify pond/ladder coverage, edge-case building doors, post-restart `UndergroundStash`/`Tent` cargo, indoor fireplaces, and Watchtower upper levels during a live retail session.
5. **Live Modded Client Smoke-Test:** Run optional live retail `DayZ_x64.exe` modded loopback validation on Windows via `scripts/run-stage12-modded-loopback.ps1` (automated matched-PBO `@CF`/`@VPPAdminTools`, Enforce VM, and vanilla storage parity are complete).
6. **Retail Linux verification** — Validate authorized Steam joins, DLC assets and Workshop terrain collisions with matching clients.

---

## Documentation & Community

- [Architecture & Performance Design](docs/ARCHITECTURE.md)
- [Clean-Room Engineering & Copyright Policy](docs/CLEAN_ROOM_POLICY.md)
- [Contributing Guidelines](CONTRIBUTING.md)
- [Code of Conduct](CODE_OF_CONDUCT.md)
- [Security Policy](SECURITY.md)

---

## License

Dual-licensed under either of:

- **MIT License** ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)

at your option. Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work by you, as defined in the Apache-2.0 License, shall be dual-licensed as above, without any additional terms or conditions.

---

## Disclaimer & Legal Note

This repository contains a clean-room Rust server implementation intended for interoperability with your own legally owned copy of DayZ / DayZ Server. No proprietary Bohemia Interactive executables or copyrighted game asset files are distributed in this repository.
