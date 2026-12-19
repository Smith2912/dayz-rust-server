# Player systems verification

Run the [Windows LAN server](../README.md#quick-start-windows-lan--direct-connect) with a disposable profile and two retail clients. Use one survivor as the actor and the other as the observer or patient. Record the build, map, coordinates, object class, starting quantity and final quantity for any mismatch.

## Automated checks

- `cargo test --workspace --offline --locked` exercises simulation, saved inventory, action decoding and routing, movement recovery (`NaN`/`Inf` immediate kick, smooth `UpdateDayZPlayer`/`UpdateNetworkInputActions` clamp recovery), water, throws, `UndergroundStash` nested cargo persistence, `spawn_product` metadata, proximity combat traps, and cultivation. Windows also runs the paired client fixtures.
- `cargo test --offline --locked -p dayz-bootstrap --bin dayz-server water_and_treatment_actions_bind_source_item_and_patient` runs the Windows transport fixture for blood collection, IV crafting, target range, liquid transfer, force drinking and pond validation.
- `cargo check --workspace --all-targets --offline --locked --target x86_64-pc-windows-gnu` type-checks the Windows server and fixtures from a machine with that Rust target installed.

## Retail checks still open

| Scenario | Expected server behavior |
| --- | --- |
| Drink at a pond, pump, dry bank and sea | The pond supplies untreated water. The pump supplies clean water. Dry land and seawater cannot satisfy the pond action. Walk out of range mid-action and verify intake stops. |
| Pour from a canteen into a nearly full pot | The destination stops at capacity and the source retains the excess. Empty vessels remain usable. Repeat with untreated water and purification tablets. |
| Force drink, feed, inject or bandage another survivor | Only the patient receives the effect. The actor spends the item. Cancel or separate before completion and verify no extra dose. |
| Collect blood and assemble an IV | The bag retains the donor type after a handoff and inventory reconnect. Compare compatible and incompatible transfusions. Missing donor data must prevent transfusion. |
| Compare raw and cooked food before and after reconnecting, untreated water, dirty rags, prolonged cold, human meat and gas exposure | Check the disease badge and symptoms over time. Compare dry, wet and ruined clothing, mask protection and drying near a fire. |
| Move with a fractured leg, apply a splint and recover | Compare movement and correction on both clients. Check collapse, recovery and the inability to move or act while unconscious. |
| Swim at the coast and in a pond | Check water entry, buoyancy, stamina, submersion, damage after breath runs out, resurfacing and exit onto land. |
| Throw a carried item toward open ground, a slope and a building | Both clients should see the same landing position. Check the original item can be picked up exactly once. |
| Climb or vault | Compare a ladder with an unrelated building, test leaving the anchor and check low versus high barriers with full and depleted stamina. |
| Deploy, open, repair and pack a tent | Compare both client views. A tent with cargo must stay deployed; deployed tent cargo now persists across server restarts (`BB01`+`MAT1`+`CT01`/`NC01`, automated-tested; live 2-client visual check pending). Check NVG toggling and energy depletion separately. |
| Gather, fish, use a hunting trap, skin a carcass and bury or recover a stash | Check tool wear, reach, output classes and quantities (`spawn_product` sets quantity, wetness, ground registry, and `FoodStageType::Raw`, automated-tested). Repeat an action on a consumed target and confirm no duplicate output. `UndergroundStash` + buried crate + nested cargo now survive restarts and `ActionDigOutStash(211)` recovers them (automated-tested; live retail check pending). |
| Dig a plot, sow, water, fertilize and harvest | Check each slot independently. Verify dry and immature plants yield nothing, and a harvested slot cannot yield twice. |

## Limits of the simulation

Water planes, ladder access and barriers use classified WRP objects and model bounds. Unclassified features can be missed. Bounds do not describe exact shorelines, ladder rungs or rotated fence geometry. Vaulting is inferred from movement across a low obstacle. Throw launch speed and elevation, crop and trap timers, disease doses and clothing coefficients are server estimates.

The optional `INV3` section of `players.bin` uses version 1 for dry inventories, version 2 for wetness and version 3 when donor type, contamination or food stage must be saved. The reader also accepts early Section 6 saves that used version 2 for medical data. Back up profiles before downgrading. Plots, deployed tent cargo (`BB01`+`MAT1`+`CT01`/`NC01`), `UndergroundStash` + buried nested containers (`CT01`+`NC01`), and placed proximity combat traps (`BearTrap`, `LandMineTrap`, `TripwireTrap`) persist in `world_objects.bin` (backward-compatible with legacy `CT01` and `DR01`–`DR03` records). See the [crafting and camp checklist](CRAFTING_PLAYTEST.md) for restart checks. Animal snare trap timers remain in server memory.
