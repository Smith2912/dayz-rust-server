# Infected and wildlife verification

The server tests check simulation decisions, encoded state and inventory changes. Confirm visual timing, sound, map coverage and inventory presentation with retail clients. The thresholds and harvest quantities below are server tuning choices.

## Automated checks

Run from the workspace root with the locked dependencies available locally.

```sh
cargo test --offline --locked -p dayz-world --lib creature_ai
cargo test --offline --locked -p dayz-world --test wave8_ai_and_combat
```

The first command covers perception, stance-aware melee LOS (`1.2 m` erect, `0.8 m` crouch + `0.5 m` core, `0.35 m` prone + `0.25 m` core, and `0.9 m` cover occlusion), navigation, commands, melee boundaries and six species' animation updates. The second compares sequential and parallel simulation and exercises combat. On Windows, also run the coordinator tests.

```powershell
cargo test --offline --locked -p dayz-bootstrap --bin dayz-server wildlife_
cargo test --offline --locked -p dayz-bootstrap --bin dayz-server smoke_distracts
cargo test --offline --locked -p dayz-bootstrap --bin dayz-server infected_los
```

## Two-client LAN playtest

Start the [LAN server](../README.md#quick-start-windows-lan--direct-connect) with a disposable profile, a matching server installation and mission territories. Use one survivor for the encounter and keep the observer outside detection range. Wait for spawn protection to expire. Record the build, map, location, creature class and what each client saw.

| Scenario | Expected behavior |
| --- | --- |
| Approach an idle infected from the front and rear at the same distance. Repeat while crouched, prone and sprinting. | A quiet approach from behind is less noticeable. A loud approach can give away the survivor's position. Breaking contact sends the infected toward the last known position. |
| Throw an item away from the survivor, sound a vehicle horn, then repeat near smoke. | The infected investigates the noise location. Smoke obscures sight within a 4 m radius for 25 seconds. Sound can still attract attention. Smoke alone causes no blast damage. |
| Lead an infected across a low fence, then try a tall wall and a closed doorway. | A mapped barrier up to 1.6 m high with a valid landing permits a 0.65 second vault. Check for clipping, floating, repeated animations and hits across the fence. Map placement bounds are approximate. |
| Accumulate leg damage equal to 30% of maximum health. Have the observer leave and return. | The infected crawls at up to 0.8 m/s, stays grounded and cannot vault. The returning observer sees the same stance. |
| Compare swings inside and outside the start and impact boundaries. Step out during windup, or crouch/prone behind 0.9 m low cover. | Start requires 1.45 m and ±55°. Impact requires 1.65 m and ±65° with stance-aware clear line of sight (server blocks crouch/prone ghost hits behind 0.9 m cover and during clamp divergence, automated-tested; live 2-client visual re-check pending). |
| Observe wolf, bear, deer, boar, hare and hen near and far, then leave and re-enter replication range. | Both clients see turns, movement, stops and death at the same location. Check transitions near 100 m and 160 m. Wolves and bears pursue, while prey flee. |
| Hunt an animal (or skin a dead player). Take the carcass item, then skin with a held cutting tool. Repeat without taking the item. | A carcass holds one meat portion. Skinning takes 2.5 seconds, releases unclaimed cargo at the carcass, registers `spawn_product` metadata (`quantity`, `wetness`, `FoodStageType::Raw`, ground registry), and prunes skinned player corpses (`dead_player_corpses`, automated-tested; live 2-client check pending). |
| Change tools or move beyond 3 m during skinning. Then try simultaneous skinning and wait for an untouched carcass to expire. | Interrupted actions produce nothing. Only one completion consumes the body. Unclaimed cargo expires with the body after 120 seconds by default. Claimed items remain with the survivor. |
