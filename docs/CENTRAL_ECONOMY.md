# Central Economy, dynamic events and weather

## Mission inputs

The server reads these optional files from the selected mission directory. A malformed file can fail configuration loading. Use a separate playtest profile and back up saves before changing versions.

| Files | Server behavior |
| --- | --- |
| `cfglimitsdefinition.xml`, `cfglimitsdefinitionuser.xml` | Load the limits vocabulary and expand user-defined usage and value groups in item types. |
| `cfgenvironment.xml` | Read territory file paths. Without declared paths the loader falls back to territory discovery. |
| `cfgeventspawns.xml`, `cfgeventgroups.xml` | Load positions, angles, zone metadata and group layouts. Group offsets rotate with the selected site. |
| `db/globals.xml` | Use `RespawnLimit` and `RespawnTypes` as per-pass budgets, `LootSpawnAvoidance` and `CleanupAvoidance` as distances in meters, and `LootDamageMin` and `LootDamageMax` as normalized damage bounds. Zero disables wetness updates for `WorldWetTempUpdate`. |
| `cfggameplay.json` | Retain gameplay data. With `enableCfgGameplayFile=1`, monthly minimum and maximum temperatures drive ambient temperature for fireplaces. Other gameplay options are outside this integration. |
| `cfgEffectArea.json`, `cfgundergroundtriggers.json` | Use static contamination volumes, safe positions and oriented underground shelter volumes. |

The server applies `cfgeconomycore.xml` files in declaration order within each database. Partial entries inherit omitted fields. An explicit event children section replaces the list, inheriting omitted attributes from matching classes. Attachment and cargo sections override independently. A partial damage range can change one bound. Global overrides can inherit the existing variable type. Paths must be relative to the mission.

## Runtime behavior

Every minute the server checks loot lifetime, player proximity and restock thresholds. Quantity percentages use the capacity of classes with a known quantity layout. Spawnable damage settings override global defaults. Exposed ground items gain wetness in rain and dry in fair weather. Shelter is estimated from map group container names and tags. Wetness is stored server-side. The inventory reader accepts older saves. Wet inventories use `INV3` version 2 and dry inventories use version 1. Donor, contamination or cooking records require [version 3](PLAYER_PLAYTEST.md#limits-of-the-simulation) regardless of wetness.

The event scheduler checks sites every five seconds. It rotates among eligible locations, respects player and event spacing and delays cleanup near players. Without a site table the server can generate fallback coordinates. Child loot ranges and the `deloot` flag select items from the mission database. The server releases claimed loot from event cleanup, including items later dropped elsewhere.

Static contamination persists. Dynamic strikes use a 30-second chat warning and a 120-meter radius as server defaults. Gas exposure starts at impact. Underground triggers suppress exposure. A character joining in an active cloud moves to the nearest valid mission safe position when one exists. The server creates network objects and sends warnings. Exact retail particle, sound and timing behavior still needs a client playtest.

## Repeatable checks

Run from the repository root with the locked dependencies cached.

```sh
cargo test --offline --locked -p dayz-config --test beta_config
cargo test --offline --locked -p dayz-bootstrap --test ce_lifecycle
cargo test --offline --locked -p dayz-bootstrap --test ce_lifecycle eight_hours_at_map_scale -- --ignored --nocapture
```

The large test advances the loot spawner by 480 one-minute steps with 22,500 synthetic points, 200 types and a moving player position. It checks registry counts, the item cap and pending purges on every pass. The reference run began and ended with 19,382 items and replaced 58,551 expired items. Separate fixtures exercise rain, nested cleanup, event placement, pickups, gas exposure and cooldowns. These checks use simulated time and local fixtures.

## Retail LAN playtest

Use the [README setup](../README.md) on Windows with a matching server installation and retail client. After building the release binaries, start an eight-hour test with loopback metrics enabled.

```powershell
.\scripts\start-lan-playtest.ps1 -DurationSeconds 28800 -MetricsPort 29488
```

In a second PowerShell window, inspect the counters periodically.

```powershell
Invoke-RestMethod http://127.0.0.1:29488/metrics.json | Select-Object ce_*
```

The same counters appear under `central_economy` in the final report and with a `dayz_` prefix at `/metrics/prometheus`.

1. Record `ce_active_loot`, `ce_expired_total` and `ce_restocked_total` across multiple configured lifetimes. Check an occupied site and a vacated site. Verify quantities and condition after a late join, pickup, drop and restart. Compare exposed and sheltered loot during rain.
2. Track `ce_active_events` and `ce_events_expired_total`. Visit crash, train, convoy and police sites. Check headings, loot, cleanup after leaving and retained inventory. Permanent contaminated areas count toward active events.
3. Check the warning, impact time, visible and audible effects, protected underground position, safe login and eventual clearance. Record any difference between client feedback and server state. Keep private logs and retail data out of the repository.
