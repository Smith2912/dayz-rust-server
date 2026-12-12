# Wire coverage for 1.30.164446

## Message registries

The [registration table](../crates/dayz-world/src/replication_wire/catalog.rs) is the source for numeric constants, names, operations, stream routes, mask widths and field counts. Use `MessageRegistry::Client` or `MessageRegistry::Server` with `lookup`, `encode` and `decode`. The existing `ReplicationMessage` framing methods use client IDs. Choose the registry by the table used to encode the packet.

| Client | Server | Registration |
| --- | --- | --- |
| 0–149 | 0–149 | Same names and IDs |
| 150, 151 | Unavailable | AttachObject, DetachObject |
| 152–154 | 150–152 | CreateHelicopter, UpdateHelicopter, UpdatePositionHelicopter |

The [five codecs](../crates/dayz-world/src/replication_wire/aircraft.rs) use the existing network ID, integer, vector and quantized float formats. Each helicopter message shares one presence mask with its base fields. A zero-width mask consumes no bytes. Positive widths use low-order groups of seven bits with continuation flags. This resolves a discrepancy in the supplied byte counts. With the highest bit set, 16 bits require three bytes and 29 bits require five. An all-absent positive-width mask takes one zero byte.

A registration alone supplies no field boundaries. The typed decoder rejects unsupported messages. The session visitor validates a batch before dispatch. When a middle record has no known length, it preserves the whole batch as one opaque frame. It never scans for the next plausible ID. An opaque last record can use the remaining packet boundary. The receiver limits batches to 256 records and rejects nesting. Coalescing keeps prebuilt batches separate.

## Script and input handling

The [script catalogs](../crates/dayz-world/src/replication_wire.rs) expose `erpc_name`, `sync_juncture_name` and `input_udt_name`. They cover 117 ERPC values including markers and the end sentinel, 27 junctures and 17 user-data tags. Dispatch still requires an implemented handler. Diagnostic IDs grant no client privileges. In particular, ID 145 cannot register a voice peer.

Fixed juncture payloads are checked for their parameter types and trailing data. Variable inventory payloads have a checked prefix and require command-specific parsing. Juncture echoes cannot authorize an inventory drop. For user-data tag 7, the server reads the operation type and first object and leaves unverified operation tails unapplied. The legacy two-object stack fixture is handled separately.

[MoveBatch](../crates/dayz-world/src/wire_codec/moves.rs) accepts an eight-byte little-endian entity ID, a count from 1 through 64, and exactly 16 bytes per on-foot move. Each move carries a little-endian tick and three finite floats. A transport body uses MSB-first packing with a 46-bit position delta and optional 29-bit rotation. It occupies 22 or 26 bytes, or five bytes when the base position is absent. Both prefixed and bare transport snapshots are accepted. Only the latest transport snapshot has a verified layout.

The [input window](../crates/dayz-bootstrap/src/bin/dayz_server/input_window.rs) orders chunks across tick wrap and filters stale and duplicate ticks before simulation, user-data dispatch and acknowledgements. Once the server assigns a player, prefixed poses must match the object ID sent in `SelectPlayer`. The server uses its separate `NetId` internally. A single snapshot can use the packet clock. A legacy zero-clock transport snapshot falls back to the latest chunk when there is no matching tick. Movement still passes through world bounds and server reconciliation.

Open work includes field layouts for registrations without codecs, RPC-specific behavior without a verified schema, operation-specific inventory tails, older transport history and the remaining controller button and aim deltas. New layouts need clean-room field definitions or sanitized fixtures with independent expected values.

## Voice policy

The server forwards opaque Opus data. It checks sender identity and quota, then selects nearby listeners and listeners on the same powered radio preset. A listener receives one copy even when both paths apply. Mute and block settings apply to both paths.

These are server defaults pending retail measurement. At the default 40 m normal radius, whisper reaches 24 m, yell reaches 64 m and a raised powered megaphone reaches 160 m. Devices must be held and powered. Action 130 cycles eight in-memory radio presets. Action 192 raises the megaphone until action end. Presets are local indices. Retail frequency synchronization through item messages 103 and 104 remains unverified.

## Automated checks

Run from the repository root with the locked dependencies available locally.

```sh
cargo test --locked --offline -p dayz-world --test wire_164446
cargo test --locked --offline -p dayz-session --test voice_loopback
cargo test --workspace --locked --offline
cargo check --workspace --all-targets --locked --offline --target x86_64-pc-windows-gnu
```

The Windows command requires the Rust target. It checks compilation only. The loopback test uses four local UDP peers and an Opus silence frame. It checks recipient selection and forwarded bytes. It cannot verify a microphone, client audio mixer or retail device UI.

## Retail checks

Use the [Windows LAN instructions](../README.md#quick-start-windows-lan--direct-connect) with a disposable profile and three clients on the same build. Keep one listener nearby and move the other across the relevant range boundary. Record distances, voice level, device state and actual playback on each listener.

| Scenario | Expected result |
| --- | --- |
| Walk across the bubble edge, transfer control and respawn | Each visible object appears once. A cancelled create produces no delete. The controlled player has no duplicate. |
| Move continuously under packet loss, then stop | Old input windows cause no repeated action or jump back to an earlier pose. |
| Whisper, speak and yell just inside and outside each radius | Only eligible listeners hear speech. Verify both start and stop indicators. |
| Tune both radios together, retune one, switch it off and remove power | The distant listener hears only the matching powered pair. Nearby listeners hear no duplicate audio. |
| Raise and release a powered megaphone, then drop it | The extended range ends on release or loss of the held device. |
| Mute a sender, block, reset, disconnect and reconnect | Muted or blocked listeners receive no speech on either path. Reconnecting creates no stale or duplicate recipient. |
| Restart with voice disabled | No speech is forwarded. |
