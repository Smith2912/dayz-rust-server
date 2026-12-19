# Vehicles

The server runs cars, trucks, motorbikes and boats on its 50 ms simulation tick. It divides each update into steps of at most 1/60 second and limits catch-up to 250 ms. The driver supplies controls. The server computes the vehicle transform and each occupant's pose.

## Automated checks

Run these from the repository root with the locked dependencies available locally.

```sh
cargo test --offline --locked -p dayz-enforce --lib vehicles
cargo test --offline --locked -p dayz-bootstrap --bin dayz-server vehicle
cargo test --offline --locked --workspace -- --quiet
```

The first command exercises contact, terrain, gear changes, fuel, overheating, water, crash damage, shock unconsciousness, and ejection. The second exercises input decoding, an indexed building collision, fluid conservation, `VehicleRepair` NetSync broadcast & targeted wheel/part repair, part compatibility, and nested inventory restoration. On Windows it also runs `vehicle_lifecycle_seating_driving_parts_fluids_and_persistence_restart`, which connects a synthetic peer, drives through the server dispatcher, checks outbound replication, simulates a crash and reopens storage.

## Simulation and storage

- Seat zero controls driving and engine actions. Changing drivers clears the previous driver's input. The server drops stale input after 500 ms. A passenger's movement packets cannot steer the vehicle.
- Each road wheel samples terrain independently. Spring compression, wheel condition and water depth affect support and grip. Bikes require two usable wheels. Steering depends on speed, direction and available traction. Explicit shifts select manual control. Automatic mode brakes before reversing.
- Boats use the local water level from the terrain and pond index. A grounded boat loses propulsion. A submerged land engine stalls once per immersion.
- Swept bumper probes check terrain steps, static building bounds and mapped barriers. Tree and rock checks use classified map bounds. Other vehicles use oriented footprints. Impacts stop the moving vehicle at its last clear pose. Damage scales with speed. Ejection thresholds are 7 m/s for motorbikes, 10 m/s for boats and 15 m/s for cars and trucks.
- The server treats gasoline canisters as fuel, water vessels as coolant and oil canisters as oil. A fill transfers at most 10 L of fuel, 5 L of coolant or 2 L of oil, capped by available contents and tank space. The container stays in inventory.
- `world_objects.bin` retains the original `VH01` vehicle fields. The optional `VC01` extension records bulbs, attachment slots, wheel indices, cargo locations, nesting, condition, quantity and wetness. Vehicles with weapon or magazine state use `VC02`, which adds per-item metadata. At load, local indices reconnect parents and attachments to the newly created objects. The server still reads `VC01` inventories. Older records retain their saved vehicle state but cannot recover inventory they never recorded. Seats, controls and running engines reset on restart.

The dimensions, forces and impact thresholds are server tuning values. The collision model uses approximate bounds and stops the moving body without solving momentum transfer between vehicles. The server uses the existing input-action and transform codecs. Full retail `TransportMove` parity, dedicated motorbike script fields and exact part slot mappings still need client evidence.

## Two-client retail check

Use a private Windows LAN server with a disposable storage directory, the operator's own matching server assets and two retail clients. Follow the [launch instructions](../README.md#quick-start-windows-lan--direct-connect). Use a mission with active vehicle events, spawn positions and configured attachments. Record the build, mission, vehicle class, location and observations from each client for every run. These checks remain pending.

| Check | Expected result |
|---|---|
| Enter and change seats | Both clients see the same driver and passenger. An occupied seat stays occupied. Switching drivers cancels old controls. A distant interaction fails. |
| Remove and reinstall parts | The matching battery and ignition plug permit starting. Removing a required part stops the engine. A spare in the trunk has no effect. Missing wheels reduce traction. A bike with one wheel cannot drive. |
| Fill and service | Compare tank and container quantities before and after a partial fill and a full-tank attempt. Check radiator removal, heating, and `VehicleRepair` (`218..=229` targeted wheel/part repair + `UpdateCar`/`UpdateTransport` NetSync broadcast, automated-tested; live 2-client visual check pending). Verify doors, lights and horn from both clients. |
| Drive each road class | Check forward motion, steering, gear changes, braking, reverse, hill starts and uneven ground. Compare the passenger view with the driver's view. Disconnect the driver and check that propulsion stops. |
| Launch a boat | Check flotation on the sea and a mapped pond, steering, reverse, grounding, pushing back into water and restarting. Check that exiting places the player at the local water surface. |
| Test impacts | Use disposable characters in an empty area. Compare a low-speed stop with a severe collision. Verify damage once per impact, crash/ejection shock unconsciousness (`SyncJunctureMsg::unconsciousness`) & engine shutoff (automated-tested; live 2-client check pending), crew removal, on-foot movement and the ability to re-enter. |
| Check visibility and restart | Store a partly filled canister and a bag with an item inside. Move beyond the original replication bubble. Have the second client leave and return. Restart the server and verify a single vehicle, its position, condition, parts and contents, empty seats and no duplicate ground items. |
