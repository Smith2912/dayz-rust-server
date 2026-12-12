# `dayz-session`

Session handshake, channel framing, Steam authentication, VoN relay, and BattlEye RCON (`UDP 2306`) support.

- Manages connection handshake progression (`START`/`START2`, `clientState 0..10`), reliable/unreliable channel framing and CRC-32 validation, Steam GameServer ticket verification, proximity/radio VoN relay, and BERCon v2 endpoints.
