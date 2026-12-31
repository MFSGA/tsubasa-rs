#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
mkdir -p target
work=$(mktemp -d "$PWD/target/shape.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
export GOMODCACHE="$root/target/go-mod"
mkdir -p "$work/cmd/checkshape"
cp interop/shape_oracle.go "$work/cmd/checkshape/main.go"
(cd "$work" && go build -mod=readonly -o "$root/target/go-shape" ./cmd/checkshape)
cargo build --locked --release --example declare
