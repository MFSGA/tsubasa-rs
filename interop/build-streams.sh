#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
mkdir -p target
work=$(mktemp -d "$PWD/target/stream.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${TSUBASA_REF:-../tsubasa}" archive 9d262116bb47a0c2b657286ba4baf90e4cadc79c | tar -xf - -C "$work"
export GOMODCACHE="$root/target/go-mod"
mkdir -p "$work/cmd/streamcheck"
cp interop/streams_oracle.go "$work/cmd/streamcheck/main.go"
cp interop/migration_oracle.go "$work/cmd/streamcheck/migration.go"
cd "$work"
go build -mod=readonly -o "$root/target/go-streams" ./cmd/streamcheck
