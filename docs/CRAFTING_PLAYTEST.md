# Crafting and camp verification

Use a disposable profile and two clients on the [Windows LAN server](../README.md#quick-start-windows-lan--direct-connect). Record the build, recipe or action ID, ingredient classes, quantities and tool condition. Check both clients before and after leaving the area. Save a copy of the profile before testing a restart.

## Recipe coverage

At startup the server looks for the registration list in the operator's `dta/scripts.pbo`. The startup count describes how many registrations have a rule. Skipped registrations keep their position so that later IDs remain stable. If the archive exists but the list cannot be read, world crafting is disabled and the server reports the error. Without an archive, synthetic fixtures use the built-in IDs.

The server has 32 built-in two-item rules and separate single-item actions 65–75. It can also read literal two-ingredient recipes with a fixed product from the archive. The generic path requires exact ingredient names and supports repeated copies of the same output. It rejects custom predicates, scripted transformations and mixed outputs. Recipes that rely on class inheritance, color or health transfer, custom animations and script callbacks need individual comparisons. The count alone cannot establish retail parity.

## Two-client checks

| Scenario | Expected behavior |
| --- | --- |
| Craft rags and a crate | Check tool wear, four rags from the test shirt and a cost of eight planks and sixteen nails for a crate. Reverse input order. Repeat with a short stack, ruined tool, missing ingredient and interrupted action. Failed attempts should leave both inputs intact. |
| Craft a fireplace and add wood (outdoor or indoor WRP hearth) | Use kindling with a stick or firewood, or place an indoor fireplace/oven (`19..=23`) on a static WRP building (automated-tested; live client check pending). Add a piece of fuel and check the remaining stack. Test a wet source and exposed rain. A failed ignition should spend nothing. Compare smoke, drying near the fire and the five-metre boundary. |
| Roast and boil | Roast food on a sharpened stick, interrupt it, then resume. Compare with a pot containing water. Remove the food while the pot remains on the fire. Check the server stage after pickup, reconnect and a ground save. Compare the displayed stage on both clients. |
| Extinguish and restart | Use a water bottle with at least 100 units. Check the quantity drops by 100, the vessel remains and the fire stays out across a restart. Repeat with natural burnout. |
| Deploy a fence or watchtower kit | Attach logs, planks, nails, wire, and optional barbed wire (`200`/`201`). Build the base, frames, gate, Watchtower upper levels (`level_1_*..level_3_*`), or fold/deconstruct (`199`/`290`) and raise/lower flagpole flags (`288`/`289`) (automated-tested; live 2-client check pending). Try a duplicate build, an unknown part, a missing material and a distant target. Dismantling should credit salvage once and preserve supporting parts while dependents exist. |
| Lock a gate | Set a combination before attaching the lock to a closed gate. Confirm that opening and dismantling fail while locked. Verify the dial and partial raid progress across restart. Unlock and check that exactly one lock returns. |
| Deploy and pack a tent | Open and close it from both clients. Packing must fail with cargo. Deployed tent cargo persists across restarts (`BB01`+`MAT1`+`CT01`/`NC01`, automated-tested; live 2-client check pending). Empty it, pack it and restart. Check that only the packed item remains. |
| Grow a plot | Plant separate slots, water one and leave another dry. Test rainfall, treatment, fertilizer, premature harvest and a restart halfway through growth. A cleared slot should yield nothing on replay. |

## Automated checks and limits

Run `cargo test --workspace --offline --locked`. The portable suite exercises a synthetic recipe archive, invalid inputs, fuel exhaustion, cookware removal, supplied construction, lock state and crop timers. Windows also runs the paired-session test `crafting_fireplace_cooking_and_base_building_with_combo_lock`. Cross-check Windows compilation with `cargo check --workspace --all-targets --offline --locked --target x86_64-pc-windows-gnu`.

Material costs, salvage, raid damage, fuel rates and five- or ten-minute crop timers are simulation estimates. Crop growth pauses during downtime. The world store saves nine slots per plot, supplies, lock progress, deployed tent cargo (`BB01`+`MAT1`+`CT01`/`NC01`), buried stash nested containers (`CT01`+`NC01`), fire energy and ground food stages. Active cooking time and slot attachments are transient. Fire and structure updates replay when an object enters view. Indoor fireplace/oven actions (`19..=23`), base actions (`199, 200, 201, 288, 289, 290`), and Watchtower upper levels (`level_1_*..level_3_*`) are implemented and automated-tested server-side; dedicated retail food-stage packets, visible plant growth, and live 2-client visual verification remain open.
