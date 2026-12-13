# Transport and session verification

## Address selection

On Windows and Linux the dedicated server binds the game and A2S query sockets to the address supplied with `--bind-ip`. The default remains `127.0.0.1`. Use `--bind-ip=::1` for IPv6 loopback, or a local IPv6 interface address for a LAN test. Use brackets when combining an IPv6 address with a port, as in `dayz-query-probe.exe [::1]:27016`. Run separate tests for each family. A wildcard IPv6 bind does not guarantee simultaneous IPv4 service.

Session and service lookups use the full IPv6 endpoint including the scope ID. The eight-byte IPv4 metadata field is zero for IPv6. It never supplies the IPv6 route. The login queue, packet history, key ownership and pending authentication requests belong to a specific session generation.

## Login queue

Set `loginQueueConcurrentPlayers` and `loginQueueMaxPlayers` in `serverDZ.cfg`. The first controls concurrent authentication attempts and the second limits additional waiters. The transport still caps all sessions together at `maxPlayers`. A completed admission or disconnect releases an authentication slot.

The encrypted reliable `0x0ccc1542` message carries a little-endian position. A waiting client sees its one-based place in successful join order. Zero starts authentication. Steam and content checks still decide admission. Updates replace superseded retries only after a complete local send. A blocked login resumes at the first unsent message.

## Extended acknowledgments

After a verified peer sends a valid `0x0040` channel control block with magic `0xb18ac212`, that session's ACK timer sends extended feedback. Other sessions keep the standard header. The server samples verified datagram bytes over intervals of at least one second and reports bytes per second. It initializes the peer estimate from the first nonzero sample, then gives each new nonzero sample one-quarter weight.

The payload starts at frame byte 24. The four little-endian words are the magic, receive rate, inclusive high sequence and inclusive low sequence. Each following word covers 32 sequences starting at the low end, least significant bit first. Only whole groups count. The local receive history covers 256 sequences, so the server emits at most eight words. Decoding borrows the indicated words from the frame and checks bounds before updating channel state. An explicit bit takes precedence where header history overlaps the range.

## Automated checks

Run on Windows or [Linux](LINUX_AND_SOAK.md) with the locked dependencies available.

```powershell
cargo test --offline --locked -p dayz-transport -p dayz-session
cargo test --offline --locked -p dayz-bootstrap --bin dayz-server
cargo run --offline --locked -p dayz-transport-probe -- --run-loopback
cargo run --offline --locked -p dayz-transport-probe -- --run-loopback-v6
```

The [codec tests](../crates/dayz-session/src/handshake/ack.rs) compare the 20-byte and 24-byte clean-room examples byte for byte. The [recovery test](../crates/dayz-session/src/handshake/manager_windows/tests/recovery.rs) uses four loopback clients, eight successive generations per endpoint and both IP families. Each generation receives 96 encrypted reliable data frames. The receiver discards every fourth frame before decryption and sends its actual bitmap. The test checks that all 24 gaps per generation are retransmitted, the reliable queue drains, and the previous generation cannot retire its replacement. It installs fresh test keys directly. Separate handshake tests exercise RSA exchange and encrypted traffic in both directions.

## Retail checks still open

1. Run the [LAN server](../README.md#quick-start-windows-lan--direct-connect) with a disposable profile. Check game and query traffic separately for IPv4 and IPv6. Record client or launcher limitations separately from server socket errors.
2. Set the concurrent login limit to one, allow at least three waiters, and connect four clients together. Check positions as clients complete authentication or leave the queue. Reconnect a waiting client and confirm it joins at the back.
3. On a controlled test network, repeat joins under intermittent loss and reordering. Check that reliable updates recover, disconnected players disappear, and a new session on the same endpoint receives only its own messages. Record aggregate counts and timings without tickets, keys or player identifiers.
