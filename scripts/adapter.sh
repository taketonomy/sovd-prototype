#!/usr/bin/env bash
# Runs the prototype together with the OpenSOVD Classic Diagnostic Adapter.
#
#   scripts/adapter.sh        start both, stop with Ctrl+C
#   scripts/adapter.sh test   run the end-to-end test against the adapter
#
# The first run downloads and builds a pinned version of the adapter in .cda/.
set -euo pipefail
cd "$(dirname "$0")/.."

revision=5e4e2faade4d3b022858bde0d32aae3efbf60221
repository=https://github.com/eclipse-opensovd/classic-diagnostic-adapter
export CDA_DIR="$PWD/.cda/$revision"

if [ ! -x "$CDA_DIR/opensovd-cda" ]; then
    source="$CDA_DIR/source"
    mkdir -p "$source" "$CDA_DIR/databases"
    git -C "$source" init -q
    git -C "$source" fetch -q --depth 1 "$repository" "$revision"
    git -C "$source" checkout -q FETCH_HEAD
    cargo build --locked --manifest-path "$source/Cargo.toml" -p opensovd-cda \
        --target-dir "$source/target"
    cp "$source/testcontainer/odx/FLXC1000.mdd" "$CDA_DIR/databases/"
    cp "$source/target/debug/opensovd-cda" "$CDA_DIR/"
fi

if [ "${1:-}" = test ]; then
    exec cargo test --test adapter -- --ignored
fi

cargo build
(cd "$CDA_DIR" && exec ./opensovd-cda --config "$OLDPWD/cda/opensovd-cda.toml" \
    --databases-dir databases) &
adapter=$!
trap 'kill "$adapter" 2>/dev/null || true' EXIT
CDA_URL=http://127.0.0.1:20002 cargo run
