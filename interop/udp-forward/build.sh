#!/usr/bin/env bash
# Build the loopback-only load generators without adding benchmark dependencies
# to either implementation. The two server gateways use the normal build.
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD
bench=$root/interop/udp-forward
out=$root/target/udp-forward
mkdir -p "$out"
work=$(mktemp -d "$out/build.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
export GOMODCACHE="$root/target/go-mod"
bash interop/build-streams.sh
git -C "${TSUBASA_REF:-../tsubasa}" archive "$(<interop/upstream.rev)" | tar -xf - -C "$work"
mkdir -p "$work/cmd/load"
cp "$bench/client.go" "$work/cmd/load/main.go"
(cd "$work" && go build -mod=readonly -o "$out/go-load" ./cmd/load)

cargo build --locked --release --features profiles --example gateway
# Reuse the exact dependency versions from this checkout. Only the local
# harness package is missing from the copy of the root lockfile.
mkdir -p "$work/client/src"
cp Cargo.lock "$work/client/"
cp "$bench/client.rs" "$work/client/src/main.rs"
cat >"$work/client/Cargo.toml" <<'TOML'
[package]
name = "rust-load"
version = "0.1.0"
edition = "2024"

[dependencies]
tsubasa-wire-research = { path = "../../../..", features = ["profiles"] }
tokio = { version = "1.54", features = ["rt-multi-thread", "sync", "time", "macros"] }
serde_json = "1"
nix = { version = "0.31.3", default-features = false, features = ["socket"] }
TOML
cargo build --release --offline --manifest-path "$work/client/Cargo.toml" --target-dir "$out"
