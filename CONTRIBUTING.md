# Contributing to DayZ Rust Dedicated Server

Thank you for your interest in contributing! This project uses the living checklist in [README.md](README.md) to track progress toward full vanilla DayZ `1.30.164446` server parity and production readiness.

---

## 1. Mandatory Clean-Room Engineering Rules

All contributors **must** follow [docs/CLEAN_ROOM_POLICY.md](docs/CLEAN_ROOM_POLICY.md):

1. **No Proprietary Game Assets or Binaries:**
   - **Never** commit, upload, or paste copyrighted Bohemia Interactive files (`.pbo`, `.ebo`, `.wrp`, `.nm`, `.p3d`, `.bikey`, `.bisign`, `DayZServer_x64.exe`, `DayZ_x64.exe`, `steamclient64.dll`, or retail `.c` script dumps) into code, tests, fixtures, issues, or pull requests.
   - Retail assets are read only at runtime from the server operator's legally owned local Steam DayZ Server installation.
2. **No Decompiled Source Code:**
   - Write original Rust implementations based on clean-room interoperability specifications, wire-protocol observations, and documented behavior. Do not copy decompiled C/C++ or proprietary Enforce script bodies into the repository.
3. **No Secrets or Personal Data:**
   - Never commit private keys, Steam tokens, RCON passwords, server configs with real credentials, real player SteamIDs, or machine-specific local filesystem paths.

Pull requests violating these rules will be closed immediately and must not be merged.

---

## 2. Finding Work

- Check the **In-Depth Project Progress Checklist** and **Immediate Next Priorities** in [README.md](README.md).
- Open or comment on an existing GitHub Issue before taking on large architectural changes so work stays coordinated.
- Prefer small, focused PRs targeting one subsystem or checklist item at a time.

---

## 3. Development Workflow

### Local Prerequisites
- Stable Rust toolchain (`2024` edition)
- On Windows, a legal Steam installation of **DayZ Server** (`1.30.164446`) if you are running live playtests with `scripts/start-lan-playtest.ps1`

### Build & Test Commands
Run the workspace checks before opening a PR:

```powershell
# Type-check all crates
cargo check --workspace --locked

# Run unit and integration tests
cargo test --workspace --locked -- --quiet

# Build release binaries
cargo build --release --locked -p dayz-bootstrap --bin dayz-server -p dayz-query --bin dayz-query-probe
```

Avoid modifying `Cargo.lock` unless an intentional dependency change was discussed and approved.

---

## 4. Pull Request Standards

- Keep diffs clean, focused, and well-commented (explain *why* non-obvious protocol invariants exist).
- Add or update unit/integration tests covering any protocol codec, world simulation, anti-cheat, or gameplay change you introduce.
- Never disable or relax security checks, signature verification, or anti-cheat bounds to work around a test failure.
- If your PR completes or advances a tracked checklist item, update the corresponding checkbox in [README.md](README.md) in the same PR.
- Conduct yourself according to our [Code of Conduct](CODE_OF_CONDUCT.md).

---

## 5. Licensing of Contributions

This project is dual-licensed under the **MIT License** ([LICENSE-MIT](LICENSE-MIT)) or **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE)), at the user's option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this work by you (as defined in the Apache-2.0 License) shall be dual-licensed under `MIT OR Apache-2.0`, without any additional terms or conditions.
