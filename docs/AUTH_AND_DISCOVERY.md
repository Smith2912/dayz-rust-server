# Authentication and Community discovery

The server on Windows and Linux uses Steam GameServer for ticket validation and optional public listing. It answers DayZ launcher queries on its own UDP socket. BattlEye RCON (BERCon), Steam secure status, built-in gameplay checks and the optional BattlEye server adapter have independent roles.

The commands below use Windows PowerShell. For Linux, see [build and startup instructions](LINUX_AND_SOAK.md). Use the Linux executable names without the `.exe` suffix and absolute paths to the Linux libraries. Live Linux vendor integration still needs verification.

## Run a public server

Binding a LAN interface or enabling `--steam-auth` alone leaves master advertising off. To request a public listing, use a legal DayZ Server installation, a distinct game and query port, a non-loopback IPv4 bind, and a unique hostname. Use a configuration with server-side anti-cheat enabled. Both public and adapter modes require real players, Steam authentication and `verifySignatures=2`.

```powershell
$root = Join-Path ${env:ProgramFiles(x86)} 'Steam\steamapps\common\DayZServer'
$serverArgs = @(
    'run', "--server-root=$root", "-config=$root\serverDZ.cfg",
    '--bind-ip=0.0.0.0', '-port=2302', '--query-port=27016',
    '--steam-auth', '--verify-signatures=2', '-noFilePatching', '-dologs'
)
# A server with these arguments uses the built-in checks only.
& .\dayz-server.exe @serverArgs --steam-public
```

IPv6 remains available for LAN and direct connections. Steam shared-port listing and the v1 BattlEye adapter require an IPv4 bind.

For the packaged watchdog, add `-SteamPublic` to its launch command. Keep the LAN playtest script private. Allow the configured game and query UDP ports through the host firewall and NAT with matching external ports. Allow Steamworks outbound connectivity. Keep administration and metrics endpoints on a trusted network.

- The server loads `steam_api64.dll` on Windows or `libsteam_api.so` on Linux from the selected server root. A required PBO/mod scan failure, empty catalog or missing trusted keys stops startup with signature verification enabled. Check the base and configured mod directories and their `keys` directories. A rejected PBO verdict prevents world entry.
- Steam verifies the ticket and the server checks access lists, including a banned Family Sharing owner. A later correlated rejection revokes the current session. Player spawn waits for PBO approval and any required provider approval.
- Steamworks uses anonymous logon for app 221100. The server requests advertising only after Steam reports logon with a nonzero server ID. It disables advertising on loss of identity, reactivates it on recovery, and withdraws before shutdown. The SDK schedules heartbeats via `SetAdvertiseServerActive` or the older `EnableHeartbeats` export.
- Rust owns UDP 27016 by default. Shared-port mode (`0xffff`) passes other traffic to Steamworks and drains its outgoing datagrams on the same socket. The server challenges public INFO and all RULES and PLAYER requests. Retries from the same IP can change port. Cookies expire after the current and following 30-second windows.
- The launcher and Steamworks share map, name, password state, capacity and tags. The INFO secure bit reflects Steam `BSecure`. The `battleye` keyword and login flag require a running adapter. A configured RCON password alone cannot set either.

## Licensed BattlEye integration

The project supplies the **host interface** in [dayz_be_adapter.h](dayz_be_adapter.h). The shared library that implements it requires a licensed integration. The project does not distribute a vendor SDK, client driver or working vendor adapter. Do not point this option at a retail library. The specified code runs with the server process's privileges. Use a trusted, access-controlled installation directory.

1. Obtain the approved server SDK, permission to integrate it, the supported client build and the DayZ message framing contract from the vendor. Build an x86_64 adapter for the target platform that exports all seven C functions in the header. The adapter must initialize its vendor service and confirm operational health before returning success. On failure it must release partial state.
2. Return the client message ID from `open`. The host passes one raw DayZ game message including the encoded ID to `receive`. The adapter must validate the vendor payload and supply complete outbound game messages for the reliable channel. The frame limit is 4,096 bytes. Confirm whether retail requires additional channels or batch framing before rollout. The host has no vendor-specific decoder.
3. Register the authenticated Steam identity, address and length-delimited UTF-8 name on `add`. Correlate all events by the supplied opaque request ID. Purge pending work on `remove`. The ID is scoped to one process and login generation. Never correlate a delayed event by IP or player name.
4. Pump the licensed service from `tick`. Return failure on service loss. Keep calls nonblocking and queue asynchronous callbacks inside the adapter. The host polls up to 256 events per game tick. Return a verified event only for a current positive vendor decision. Supply fresh proof within 30 seconds of registration and before each 30-second lease expires. These are host deadlines. Confirm compatibility with the licensed heartbeat cadence. A received client message alone never renews a lease.
5. Return kicks promptly. A kick or expired lease removes the player. Initialization failure, a failed service tick or an invalid poll result stops the server. Unregister clients and release vendor resources before returning from `close`. Coordinate RCON ownership so a second service does not bind the same port.

For private validation, set `DAYZ_BE_ADAPTER` to the trusted adapter's absolute library path. Use the arguments above without the public flag. The packaged watchdog accepts `-BattlEyeAdapter`.

```powershell
& .\dayz-server.exe @serverArgs "--battleye-adapter=$env:DAYZ_BE_ADAPTER"
```

## Acceptance checks

Run the automated tests with `cargo test --workspace --offline --locked`. The synthetic provider exercises approval, expiry, stale events and revocation. Vendor behavior and public discovery still need the following live checks.

| Check | Evidence required |
| --- | --- |
| Local query | Run `dayz-query-probe.exe 127.0.0.1:27016` with the wildcard bind. Check INFO name, map, game port, build, password, tags and Steam ID after logon. The probe is loopback-only. |
| Authentication and PBO | Join with an authorized matching client, then check a rejected ticket, banned owner, wrong mod signature and missing server keys. Only the matching client may enter the world. |
| Protection | Test the vendor-approved client and an unapproved client. Confirm login flags and tags, heartbeat renewal beyond 30 seconds, kick, reconnect, and service outage shutdown. Repeat with RCON enabled. |
| Public discovery | Verify the console reports `[steam] advertising=true`. Search the exact hostname in the **Community** tab from two independent geographic regions outside the server LAN. Join from each browser result. Record UTC, region, build, visible player count, mod list and join result without player identifiers. |
| Recovery | Refresh both browsers across several heartbeat intervals. Confirm listing recovery after Steam reconnect and disappearance after shutdown, allowing for browser caches. Repeat with a non-default query port. |

`steam_public_requested` records configuration. `steam_listing_activations` counts SDK enable requests and `steam_shared_packets_sent` counts outgoing SDK datagrams. Only a remote browser result confirms visibility. A server absent from Community may still answer direct queries. Check Steam logon, publisher listing permissions, NAT, firewall and browser filters independently.
