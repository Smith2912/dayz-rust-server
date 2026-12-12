# `dayz-bootstrap`

Dedicated server executable (`dayz-server`) and orchestration layer for the DayZ `1.30.164446` Rust dedicated server.

- CLI argument handling (`-config`, `-port`, `-profiles`, `-mod`, `-dologs`, `-adminlog`, `-netlog`)
- 1 ms authoritative tick loop, player session coordinator, and 338-action user action manager (`stage4` / `stage5`)
- UDP game socket (`2302`), A2S query socket (`27016`), BERCon (`2306`), and `/metrics` HTTP endpoint
- Load benchmarking example (`examples/server_load_bench.rs`)
