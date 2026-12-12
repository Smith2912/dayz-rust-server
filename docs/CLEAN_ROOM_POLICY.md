# Clean-Room Engineering & Copyright Compliance Policy

This project is an independent, clean-room Rust server implementation built for network and file-format interoperability with legally owned DayZ `1.30.164446` clients and dedicated server assets.

To protect contributors and the repository from copyright or licensing issues, every commit and pull request must adhere strictly to these rules.

---

## What Is Allowed

- Original Rust code implementing network framing, cryptography, wire serialization/deserialization, query protocols (`A2S_*`), BERCon (`UDP 2306`), PBO/WRP/P3D/NavMesh binary parsers, XML configuration parsers, spatial filtering, AI state machines, and game simulation.
- Clean-room technical specifications describing packet layouts, bit-field ordering, state machines, and behavioral contracts in original prose or tables.
- Small, self-written synthetic test fixtures (e.g., byte vectors, synthetic JSON cases, synthetic XML configs, synthetic test SteamIDs such as `76561198000000001`).

## What Is Strictly Prohibited

1. **No Bohemia Interactive Binaries or Game Assets:**
   - Do **not** commit or attach `.pbo`, `.ebo`, `.wrp`, `.nm`, `.p3d`, `.bikey`, `.bisign`, `.dll`, or `.exe` files from any game installation.
   - Operators must supply their own legally owned Steam DayZ Server files at runtime via `-profiles`, `-config`, and server root flags.
2. **No Retail Script Sources or Decompiled Code:**
   - Do **not** copy `.c` script implementations from `dta\scripts.pbo` or Workshop mods into this repository.
   - Do **not** commit raw binary memory dumps, vtables, RTTI captures, or decompiler output.
3. **No Personal Credentials or Machine-Specific Artifacts:**
   - Do **not** commit API keys, GitHub tokens, RCON passwords, real player SteamIDs, `BEServer*.cfg`, `serverDZ.cfg`, persistence databases (`players.bin`, `world_objects.bin`), or local paths (such as `C:\Users\<name>\...`).

## Runtime Asset Model

When running `dayz-server`, the binary reads vanilla world maps (`WRP`), navigation meshes (`navmesh.nm`), mission configs (`types.xml`, `mapgrouppos.xml`, etc.), `.bikey`/`.bisign` metadata, and Steam `steamclient64.dll` directly from the host's local DayZ Server installation directory. Nothing proprietary is redistributed in source or binary releases of this project.
