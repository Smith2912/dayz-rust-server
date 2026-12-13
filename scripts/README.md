# Server Operational & Verification Scripts

See [Linux operations and simulated QA](../docs/LINUX_AND_SOAK.md) for the native server and the accelerated load benchmark. The PowerShell scripts below target Windows.

## Quick Start (LAN Playtest)

```powershell
# Build release binaries first:
cargo build --release --offline --locked -p dayz-bootstrap --bin dayz-server --bin dayz-query-probe

# Start the local LAN playtest server:
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\start-lan-playtest.ps1

# Query A2S status:
.\target\release\dayz-query-probe.exe 127.0.0.1:27016
```

## Available Scripts

- `package-linux.sh` packages the native release server, query tool, benchmark and smoke test for x86_64 Linux.
- `linux-smoke.py` starts isolated Linux server processes with temporary missions, synthetic peers and loopback UDP and HTTP checks.

- `start-lan-playtest.ps1` — Launches `dayz-server.exe` configured for local LAN/direct-connect testing.
- `package-windows-dropin.ps1` — Packages a Windows server binary, scripts, and sample config into an output folder.
- `run-beta-dedicated-smoke.ps1` — Basic dedicated server startup and query smoke test.
- `run-stage5-spawn-loopback.ps1` through `run-stage13-ops-and-deployment.ps1` — Automated staged loopback verification suites covering spawn, AABB/movement, in-game interactions, survival/AI, production persistence, multiplayer, combat, modded RPCs, and operations.
- `run-multiclient-soak.ps1`, `run-long-soak.ps1`, `run-perf-benchmark.ps1` — Multi-client soak and performance benchmark harnesses.

By default, all scripts resolve paths relative to the repository root and require a legal local installation of Steam **DayZ Server** (`C:\Program Files (x86)\Steam\steamapps\common\DayZServer`, overridable via `-ServerDir`).
