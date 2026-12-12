# `dayz-world`

World state, terrain, replication wire protocol, navigation, and Central Economy crate for the DayZ Rust server.

- `.423` wire primitives, `NetworkMessageType` replication codecs, NetSync encoders, and `.agr` animation codecs
- WRP32 terrain heightfield interpolation, static P3D building door indexes, and demand-paged Recast/Detour `.navmesh` pathfinding
- Spatial `NetworkBubble` filtering, infected AI locomotion/aggro, and Central Economy spawn/restock placement
