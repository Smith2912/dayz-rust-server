# Static world collision and door verification

The server reads the operator's local world, model and mission files. The tests generate their own small archives in a temporary directory.

## Collision backends

The default build uses Rust segment and swept-box tests against triangles. To use native [Bullet](https://github.com/bulletphysics/bullet3) collision detection, set `BULLET_ROOT` **at build time** to a single-precision SDK prefix containing `include/bullet/btBulletCollisionCommon.h`. The build links `BulletCollision` and `LinearMath` from `lib` or `BULLET_LIB_DIR`. It requires a C++14 compiler and archiver. Use a Visual Studio developer shell on Windows. If using shared libraries, make them available to the loader when running the binary.

```powershell
$env:BULLET_ROOT = "C:\SDKs\bullet"
cargo test --locked -p dayz-world --lib
cargo build --release --locked -p dayz-bootstrap --bin dayz-server
```

On Linux with the distribution's `libbullet-dev` installed, run the following from the workspace root.

```sh
BULLET_ROOT=/usr cargo test --locked -p dayz-world --lib
cargo test --locked -p dayz-bootstrap --bin dayz-server door_storage
```

The dedicated server startup record reports `static_bullet_enabled`, `static_mesh_colliders`, `static_colliders`, `static_buildings_indexed`, `navmesh_loaded` and `navmesh_tiles`. Subtract the mesh count from the collider count for the number of bounds-only placements. Missing placements are outside both counts.

## Coverage and limits

- The loader reads unpacked PBO members. It locates the classified table in the first 24 MiB of the WRP. It accepts additional WRP32 placements from runs of at least three valid transforms when the model table and a classified position agree. It handles rotation and uniform scale. For classified records without transforms it looks for a matching class and rounded position in `mapgrouppos.xml`, then falls back to identity orientation.
- ODOL parsing targets the v56 layout. It checks face and vertex arrays, handles LZO compression, splits quads, and follows static proxies up to four levels deep. It prefers Geometry, then ViewGeometry and FireGeometry, favoring the level with more identifiable door selections. The parser uses bounded searches for these arrays. Other layouts, missing archives and unresolved proxies can leave gaps. Classified models without usable triangles retain coarse bounds for visibility. Movement sweeps ignore those envelopes so players can still enter buildings.
- Bullet uses immutable triangle meshes, ray tests and convex sweeps. The server sweeps a stance-sized box with step clearance. This is static collision detection. Open panels are excluded from collision until closed. The simulation does not model the swept hinge arc, a swung panel's new position or general rigid-body dynamics.
- An action uses the ViewGeometry component ordinal. Message 100 uses the logical door index. Each logical door can drive multiple animation sources. A unique nearby panel can resolve an unknown component on a known building. Ambiguous matches stay unresolved. Geometry-derived doorway positions take priority over cursor positions. Wide gates contribute additional samples to Detour.
- `DR03` in `world_objects.bin` stores the complete flag vector and known positions of open and explicitly closed doors. `DR01` and `DR02` remain readable. An old open flag without a saved position or usable geometry can restore the animation but cannot identify a navigation portal. Back up storage before testing with older server builds.

## Local retail verification

Point `DAYZ_SERVER_ROOT` at a legally installed ChernarusPlus server. The ignored test checks terrain, door indexing, collision loading and navigation, and prints the number of models with unresolved components.

```powershell
$env:DAYZ_SERVER_ROOT = "C:\Program Files (x86)\Steam\steamapps\common\DayZServer"
cargo test --release --locked -p dayz-world --lib real_chernarus_assets_map -- --ignored --nocapture
```

1. Start the LAN server with a separate persistence directory. Record the startup counts. Investigate zero mesh or navigation counts before accepting results.
2. Use two clients. Open a twin gate from each side. Confirm both leaves move together and a separate door remains unchanged. Test a building with multiple floors and a gate with a nested target.
3. Leave the replication radius, change the gate from the other client, and return. Confirm the current state on both clients. Repeat after reconnecting.
4. Leave one door open and explicitly close another. Shut down cleanly, restart with the same storage and rejoin. Check animations, visibility and traversal. Confirm infected can follow through the open portal and stop at the closed one. Reverse the states and repeat.
5. Check a doorless building, interior partition, tilted structure, tree trunk, rock, ladder and proxy. Verify clear gaps and solid surfaces from both sides. Check standing, crouched, prone and ladder movement. Record class, world position, component and observed behavior for any mismatch.
