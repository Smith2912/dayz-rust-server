<p align="center">
  <img src="assets/icon.png" alt="DayZ Rust Dedicated Server Icon" width="128" />
</p>

# DayZ Rust Dedicated Server (`1.30.164446`)

Clean-room Rust server for **DayZ 1.30.164446**. The current alpha is for private playtests on Windows and Linux x86_64. It supports ChernarusPlus, Livonia (Enoch), Sakhal and custom Workshop terrains.

## Test v0.1.0-alpha.3

[Release notes and downloads](https://github.com/Smith2912/dayz-rust-server/releases/tag/v0.1.0-alpha.3) · [SHA-256 checksums](https://github.com/Smith2912/dayz-rust-server/releases/download/v0.1.0-alpha.3/SHA256SUMS.txt) · [Report a test result](https://github.com/Smith2912/dayz-rust-server/issues/new)

| Download | Start here |
|---|---|
| [Windows x86_64 ZIP](https://github.com/Smith2912/dayz-rust-server/releases/download/v0.1.0-alpha.3/dayz-rust-server-v0.1.0-alpha.3-windows-x86_64.zip) | [Start a private server](#quick-start-windows-lan--direct-connect) with your matching Steam DayZ Server installation. |
| [Linux x86_64 tarball](https://github.com/Smith2912/dayz-rust-server/releases/download/v0.1.0-alpha.3/dayz-rust-server-v0.1.0-alpha.3-linux-x86_64.tar.gz) | [Run four simulated missions](#quick-start-on-linux) with Python 3, then try your own mission files. |

**Protect your saves.** Extract into a new folder, use a fresh test profile and keep a separate persistence directory for each map. Back up existing data before experimenting. Both bundles include the server and a query probe. You supply game assets and any licensed libraries for retail play.

**Known limits.** Linux Steam joins, licensed BattlEye integration and some retail terrain features still need live testing. The 12-player simulated soak and eight-hour economy test passed. A 120-player simulation missed 56 of 216,000 tick deadlines on a shared host. See the [performance report](docs/PERFORMANCE_HANDOFF.md) before sizing a server.

## Quick start on Linux

The archive targets Ubuntu 24.04 x86_64 with glibc and OpenSSL 3. In the download directory, compare the hash with the Linux entry in the release checksums, then run the smoke test.

```sh
sha256sum dayz-rust-server-v0.1.0-alpha.3-linux-x86_64.tar.gz
tar -xzf dayz-rust-server-v0.1.0-alpha.3-linux-x86_64.tar.gz
cd dayz-linux-x86_64
python3 scripts/linux-smoke.py ./dayz-server
```

Expect four JSON lines for Enoch, Sakhal, a Workshop fixture and a custom map with explicit bounds. The script creates temporary missions, checks loopback UDP and metrics, and stops each server. It requires no game files. For a real mission, follow [Linux operations and map selection](docs/LINUX_AND_SOAK.md) and use `./dayz-server` in place of `target/release/dayz-server`.

## Quick Start (Windows LAN / Direct Connect)

Install **DayZ Server 1.30.164446** through Steam. In PowerShell, compare the ZIP hash with the Windows entry in the release checksums. Extract the archive and start a local test using the bundled launcher. Adjust `-ServerRoot` if Steam uses a different library.

```powershell
$zip = '.\dayz-rust-server-v0.1.0-alpha.3-windows-x86_64.zip'
Get-FileHash $zip -Algorithm SHA256
Expand-Archive -LiteralPath $zip -DestinationPath .\dayz-alpha3
Set-Location .\dayz-alpha3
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

## Build from source

Use stable Rust with the 2024 edition. Linux build dependencies are listed in the [operations guide](docs/LINUX_AND_SOAK.md#build-and-run). Prebuilt archives work without Rust.

```sh
cargo fetch --locked
cargo test --workspace --offline --locked
cargo build --release --offline --locked -p dayz-bootstrap --bin dayz-server -p dayz-query --bin dayz-query-probe
```

The local Linux suite passed 1,181 tests with 71 ignored. [CI](.github/workflows/ci.yml) also checks Windows and the optional native Bullet collision backend. For the Windows source checkout, see [LAN playtest scripts](scripts/README.md).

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
| 3 | Wire Protocol, Replication & Spatial Bubble | 🟡 Retail checks pending | Complete ID tables, movement batches and UDP voice tests. [Wire coverage and remaining checks](docs/WIRE_PROTOCOL.md) |
| 4 | World, Terrain, Static Doors & NavMesh | 🟡 Retail verification pending | WRP32, multi-wing gates, restart tests, Detour and static triangle collision with optional Bullet. [Coverage and checks](docs/WORLD_COLLISION.md) |
| 5 | Central Economy (CE), Dynamic Events & Weather | 🟡 Retail verification pending | Startup loot and weather sync live. Mission-driven events and eight hours of simulated CE turnover tested |
| 6 | Player Movement, Inventory, Actions & Survival | 🟡 Retail checks pending | Server actions, medical effects, water movement and thrown items implemented. [Playtest checklist](docs/PLAYER_PLAYTEST.md) |
| 7 | Combat, Firearms, Weapon FSM & Explosives | 🟡 Needs Live Playtest | Combat validation and inventory fixes need live client playtesting. Trap triggers remain unverified. |
| 8 | Infected AI & Wildlife | 🟡 Server implemented, retail checks pending | Directional detection, distractions, vaulting, crawling, six wildlife species, hunting and carcass loot. [Verification guide](docs/CREATURE_PLAYTEST.md) |
| 9 | Crafting, Fireplaces, Base Building & Horticulture | 🟡 Server rules and partial retail coverage | Installed recipe lookup, material costs, fire and plot persistence. [Verification checklist](docs/CRAFTING_PLAYTEST.md) |
| 10 | Vehicles (Cars, Trucks, Motorbikes & Boats) | 🟡 Retail checks pending | Server driving, suspension, collision damage, ejection and persistent cargo implemented. [Vehicle tests and playtest](docs/VEHICLES.md) |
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
- ✅ **DONE** — UDP `27016` `A2S_INFO`, `A2S_RULES`, and `A2S_PLAYER` matching DayZ Launcher `1.30.164446` (`shard<id>` prefix, shared Steam query-port handling, BattlEye tag omitted when disabled)
- ✅ **DONE** — BattlEye RCON (`UDP 2306`) BERCon v2 protocol with IP-based lockout and UTF-8 safe response chunking
- ✅ **DONE** — Server-side anti-cheat sanity checks (inventory validator wired to `INPUT_UDT_INVENTORY`, ladder proximity, speed/reach bounds)
- 🟡 **VENDOR INTEGRATION** — The optional `--battleye-adapter` host handles registration, game messages, approval deadlines, kicks and shutdown. A licensed adapter, vendor framing validation and protected retail playtest are still required.
- 🟡 **LIVE CHECK** — `--steam-public` enables Steamworks master registration, SDK heartbeats and shared query-port traffic after logon. [Multi-region Community browser verification](docs/AUTH_AND_DISCOVERY.md#acceptance-checks) remains pending.

### 3. Wire Protocol, Replication & Spatial Bubble
- ✅ **DONE** — `.423` wire primitives (ULEB128, zigzag `i32`, 7-bit presence masks, quantized vectors/matrices/quats, `RString`, `ParamsWriter`/`QStreamWriter`)
- ✅ **DONE** — `1.30.164446` registration metadata for all 155 client and 153 server IDs, including stream routing and field counts. Typed attachment and helicopter codecs handle the shifted IDs in single messages and batches.
- ✅ **DONE** — Catalogs for `ERPCs` (−4 through 112), `SJ_*` (0 through 26) and `INPUT_UDT_*` (1 through 17), plus the 338-action table
- ✅ **DONE** — Retail NetSync `[Bools | Ints | Floats]` alignment across `ZombieBase` and item, vehicle and building encoders
- ✅ **DONE** — Spatial bubble actor priority, controlled-object exclusion, immediate refresh on radius or control changes and cancellation of deferred creates
- ✅ **DONE** — `UpdateNetworkInputActions(9)` supports 1–64 timestamped on-foot moves and a bit-packed transport snapshot with optional rotation and network ID prefix. Repeated input ticks are processed once.
- ✅ **DONE** — UDP loopback tests for proximity, tuned radio and raised megaphone delivery, plus relay tests for quota and listener filtering
- 🟡 **PARTIAL / PLAYTEST** — Unverified field layouts, RPC behaviors, controller deltas and older transport history remain open. Retail audio playback and device tuning need a [multi-client playtest](docs/WIRE_PROTOCOL.md#retail-checks).

### 4. World, Terrain, Static Buildings/Doors & NavMesh
- ✅ **DONE** — Retail WRP32 terrain heightfield bilinear interpolation (`dayz-world`)
- ✅ **DONE** — Demand-paged Recast/Detour `.navmesh` loading, A* and funnel pathfinding, surface movement, terrain grounding and dynamic door blocking
- ✅ **TESTED** — Static component resolution, multiple gate leaves and independent animation sources. The server handles direct `InteractBuilding(100)` requests and sends `UpdateBuilding(99)` on entry to the replication radius.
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
- ✅ **DONE** — Authoritative on-foot movement validation, 1 ms tick loop, terrain height tracking, and single-batch fall damage
- ✅ **DONE** — Default vanilla starting loadout, `CreateLocation` (`Ground`, `Attachment`, `Cargo`, `Hands`, `ProxyCargo`), ground-to-hands/inventory manipulation, and stack split/combine
- ✅ **DONE** — Core interactions working live: doors, water pumps, eat/drink, bandaging, opening canned food, and roadflare toggle
- ✅ **DONE** — Core vitals and HUD sync (`ERPC_SYNC_DISPLAY_STATUS`): health, blood, shock, stamina, hunger/thirst, temperature, bleeding, and broken legs
- ✅ **DONE** — Medical/disease state machine structs (`6` diseases, symptoms, stomach digestion, unconsciousness, restraints, blood/IVs)
- 🟡 **PARTIAL / PLAYTEST** — Pond drinking and filling, liquid transfers and purification, tent deployment and packing, hunting traps, gathering, fishing, gardening, NVGs, skinning and burial now have server handlers. Verify action payloads, timing and visible state on retail clients.
- 🟡 **PARTIAL / PLAYTEST** — Target treatment and feeding recheck reach before applying effects. Blood collection records donor type through IV crafting and transfusion. Disease exposure, garment wetness, insulation, wear, fracture speed limits and shock recovery have server rules. Retail rates and symptom presentation need comparison.
- 🟡 **PARTIAL / PLAYTEST** — Swimming, breath loss and recovery, thrown item arcs, ladder bounds and obstacle vault costs use terrain and classified WRP placements. Coverage depends on map records and approximate model bounds. See the [two-client verification checklist](docs/PLAYER_PLAYTEST.md).

### 7. Combat, Firearms, Weapon FSM & Explosives
- ✅ **DONE** — Melee combat (`INPUT_UDT_MELEE_TARGET`, `Combat.agf` hits, stagger, reach & front-hemisphere checks)
- ✅ **DONE** — Armor profile integration, ballistic solver, `CreateWeapon(43)` FSM, `FireWeapon(29)`, `ShotEventBatch(111)`, and `ImpactEffects(26..28)` wire parity
- ✅ **DONE** — Server-side shot matching, per-shot hit limits, ammunition accounting, and magazine attachment persistence with regression tests
- 🟡 **PARTIAL / PLAYTEST** — Timed explosive damage and extended damage types. Proximity triggers and non-damaging grenade effects are outside the timed damage handler.
- 🟡 **PARTIAL / PLAYTEST** — Live retail client end-to-end firearm playtest (shooting, chambering, magazine load/detach/swap, jamming, optics, recoil, bullet drop, penetration, and hit registration)
- 🟡 **PARTIAL / PLAYTEST** — Live playtest of thrown grenades/explosives, landmines/bear traps, and crouch/prone bone-accurate hitboxes

### 8. Infected AI & Wildlife
- ✅ **DONE** — Retail `infected.agr` `initialState` + `updateState` byte-for-byte replication (`MovementSpeed`, `MovementDirection`, `VariationsStance`, `IdleState`, `TurnDir`, `CMD_ATTACK/HIT/DEATH/TURN`)
- ✅ **DONE** — `ZombieBase::scriptSynchronization` (`m_MindState` audio/aggro sync), navmesh A* pathing, door/wall LOS, EMA speed smoothing, per-session LOD cadence, and unreliable routine animation updates
- ✅ **DONE** — Live playtest verified smooth infected movement (no stutter/jitter) and crash-free death/respawn flow
- ✅ **TESTED** — Infected melee checks facing and reach at swing start (±55°, 1.45 m) and impact (±65°, 1.65 m).
- ✅ **IMPLEMENTED** — Infected vault mapped low obstacles with `CMD_VAULT` and crawl after leg damage with `CMD_CRAWL`. Stance, directional sight and hearing, last known positions, thrown items, vehicle sounds and smoke influence pursuit.
- ✅ **IMPLEMENTED** — Wolf, bear, deer, boar, hare and hen use species-specific animation updates for movement, turns, alertness, injury and stopping. Wildlife deaths create lootable carcasses. Timed skinning releases remaining cargo and produces species-dependent items.
- 🟡 **RETAIL PLAYTEST** — Recheck melee, traversal, stealth, wildlife animation, hunting and inventory behavior with two retail clients. See the [automated checks and LAN scenarios](docs/CREATURE_PLAYTEST.md).

### 9. Crafting, Fireplaces/Cooking, Base Building & Horticulture
- ✅ **DONE** — Validate ingredients, quantity, condition and reach. Reject unknown recipe IDs and reserve outputs before consuming inputs.
- ✅ **DONE** — Track fire energy, weather, heat and drying, roasting and cookware. Save food stages on tracked ground items and in player inventories. Replay fireplace and structure NetSync on entry.
- ✅ **DONE** — Deploy kits, charge attached materials, check part dependencies, credit salvage and save gate, lock and tent state. Grow nine-slot plots with water, rain, fertilizer and treatment across restarts.
- 🟡 **PARTIAL** — Resolve installed recipe IDs and execute built-in and supported literal recipes. Custom script effects, remaining recipes, indoor fireplaces, watchtower parts and client food-stage and plant updates remain open.
- 🟡 **RETAIL PLAYTEST** — Verify recipe coverage, fire and smoke effects, construction costs, lock interactions, tent packing and harvest with two clients. See the [crafting and camp checklist](docs/CRAFTING_PLAYTEST.md).

### 10. Vehicles (Cars, Trucks, Motorbikes & Boats)
- ✅ **DONE** — Simulate wheel contact, damped suspension, traction, braking, automatic and manual gears, motorbike lean, boat flotation, grounding and deep-water engine stalls.
- ✅ **DONE** — Check vehicle movement against terrain, mapped obstacles and other vehicle footprints. Apply impact damage and shock, eject crew on severe impacts and synchronize seats and player positions.
- ✅ **DONE** — Equip mission-configured parts, transfer measured fuel, coolant and oil, and restore vehicle state, installed parts and nested trunk cargo across restarts.
- 🟡 **RETAIL PLAYTEST** — Verify controls, seat animations, installed parts, refueling, cargo, handling and collision behavior with two retail clients. Collision geometry and handling are approximations. See [vehicle tests and playtest](docs/VEHICLES.md).

### 11. Persistence, Modding & Enforce Scripting
- ✅ **DONE** — Async atomic binary persistence (`players.bin`, `world_objects.bin`, container cargo, rolling backups, `storageAutoFix`)
- ✅ **DONE** — Returning-player inventory and state restoration across reconnects
- ✅ **DONE** — Sandboxed Steam Workshop `.c` Enforce script VM & PBO script loader (preprocessor `#ifdef`/`#define`/`#include`, `enum`/`typedef`/`proto`/`native`, full OOP/inheritance/`modded class`/fields/methods/generics, `foreach`/`switch`, `array<T>`/`map<K,V>`/`set<T>`/`Param1`..`Param4`, `CastTo`, `CallQueue.CallLater`, `GetRPCManager().AddRPC`, and full custom `init.c` / `CreateCustomMission` runtime) + `@CF` / `@VPPAdminTools` RPC routers and symlinked Workshop mod scanning (`-noFilePatching` enforced)
- ✅ **DONE** — Automated matched-PBO `@CF` + `@VPPAdminTools` loopback verification (`verifySignatures=2` real RSA-1024 `.bikey`/`.bisign` pass & tamper/untrusted rejection, PBO `.c` + `#include` execution, `@CF`/`@VPPAdminTools` RPC allow/deny + admin actions, and persistence round-trips); optional live retail `DayZ_x64.exe` loopback smoke-testing runs on Windows via `scripts/run-stage12-modded-loopback.ps1`
- ✅ **DONE** — Vanilla SQLite `players.db` (pure-Rust SQLite 3 reader/writer verified with `sqlite3` `PRAGMA integrity_check;`) and CE `types.bin` / `vehicles.bin` storage format parity + bidirectional `dayz-server import-vanilla` / `export-vanilla` migration CLI

### 12. Operations, Multi-Map, Linux Port & QA / Soak Testing
- ✅ **DONE** — Vanilla-compatible CLI flags (`-config`, `-port`, `-profiles`, `-mod`, `-dologs`, `-adminlog`, `-netlog`), ban/whitelist enforcement, timed shutdown scheduler, and Prometheus `/metrics`
- ✅ **TESTED** — The Linux workspace suite passed locally. [CI](.github/workflows/ci.yml) targets Windows and Linux and runs four synthetic missions on Linux.
- ✅ **IMPLEMENTED** — Livonia/Enoch, Sakhal/Sakhalin and Workshop map selection, with independent X and Z bounds from WRP data or configured dimensions.
- ✅ **IMPLEMENTED** — Linux x86_64 UDP, OpenSSL transport, native library loading and graceful SIGINT/SIGTERM shutdown. Live Steam authentication and licensed adapter integration on Linux remain unverified.
- **SIMULATED QA** — [Results and commands](docs/LINUX_AND_SOAK.md#recorded-simulated-results) · [Performance agent handoff](docs/PERFORMANCE_HANDOFF.md). The 12-player soak and eight-hour economy test passed. At 120 players the simulation missed 56 of 216,000 tick deadlines without concurrent builds.
- ✅ **DONE** — [Release workflow](.github/workflows/release.yml) builds, tests and packages Windows and Linux x86_64 archives with SHA-256 checksums.

---

## Immediate Next Priorities

1. **Replication latency** — Profile missed 30 Hz deadlines at 120 simulated players using the [performance handoff](docs/PERFORMANCE_HANDOFF.md).
2. **Quick Infected Melee Cone/Reach Re-Check:** Confirm tightened `1.45m` start / `1.65m` impact reach and forward facing cone (`±55°` / `±65°`) in live combat.
3. **Firearms & Vehicles End-to-End Playtesting:** Validate shooting, reloading, ballistics, and drivable vehicles with real retail clients.
4. **Remaining Actions, Doors & World Systems:** Verify pond and ladder coverage on retail maps and finish edge-case building doors (~10%), full crafting/cooking/base-building actions, and verify loot turnover and dynamic events during an extended retail session.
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
