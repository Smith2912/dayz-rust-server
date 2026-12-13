#!/usr/bin/env bash
# Assemble a binary-only bundle from a native x86_64 Linux release build.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $(uname -sm) != 'Linux x86_64' ]]; then
    echo 'Run on x86_64 Linux with native release binaries.' >&2
    exit 1
fi
target=${CARGO_TARGET_DIR:-target}
release="$target/release"
name=dayz-linux-x86_64
staging=$(mktemp -d)
trap 'rm -rf -- "$staging"' EXIT
bundle="$staging/$name"
mkdir -p "$bundle/docs" "$bundle/scripts"
install -m 755 "$release/dayz-server" "$release/dayz-query-probe" \
    "$release/examples/server_load_bench" "$bundle/"
if [[ -f "$release/examples/sim_session_client" ]]; then
    install -m 755 "$release/examples/sim_session_client" "$bundle/"
fi
install -m 644 LICENSE-MIT LICENSE-APACHE "$bundle/"
install -m 644 docs/{LINUX_AND_SOAK.md,AUTH_AND_DISCOVERY.md,dayz_be_adapter.h} "$bundle/docs/"
install -m 644 scripts/linux-smoke.py "$bundle/scripts/"
cat > "$bundle/README.md" <<'GUIDE'
# Linux x86_64 dedicated server

Use a compatible glibc Linux host with OpenSSL 3 and Python 3. From the extracted directory, run the following commands to check the build with temporary mission files and simulated peers.

```sh
./dayz-server --help
python3 scripts/linux-smoke.py ./dayz-server
./server_load_bench --simulate 12 216000
```

See [Linux operations and simulated QA](docs/LINUX_AND_SOAK.md) for map selection, run flags and performance checks. Replace `target/release/` in source build examples with `./`. The operator supplies all game assets and any licensed libraries.
GUIDE
tar -C "$staging" -czf "$target/$name.tar.gz" "$name"
sha256sum "$target/$name.tar.gz"
