# Security Policy

## Supported Versions

Only the current tip of the `main` branch targeting retail DayZ `1.30.164446` receives security fixes and gameplay updates.

| Branch / Target | Supported |
|---|---|
| `main` (`1.30.164446`) | Yes |
| Older commits / snapshots | No |

---

## Reporting a Vulnerability

**Do not open a public GitHub Issue for security vulnerabilities.**

If you discover a remote crash / DoS vector, packet-parsing panic or memory exhaustion bug, authentication or PBO signature bypass, BERCon bypass, or server-side exploit (such as inventory duplication or unauthorized damage):

1. Report it privately using **GitHub Security Advisories**:  
   https://github.com/Smith2912/dayz-rust-server/security/advisories/new
2. Include:
   - The affected crate(s) and file paths
   - Clear reproduction steps or a minimal proof-of-concept packet/test against a local loopback server
   - Potential impact and suggested remediation, if known

---

## Responsible Testing Rules

- **Test only on servers you own or control locally.** Never test exploits, fuzzers, or denial-of-service payloads against third-party or public community servers.
- Do not include real SteamIDs, private keys, or copyrighted DayZ game assets in advisory reports.
