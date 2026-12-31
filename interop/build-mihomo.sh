#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
mkdir -p target
work=$(mktemp -d "$PWD/target/mihomo.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "${MIHOMO_REF:-../mihomo}" archive "$(<interop/mihomo.rev)" | tar -xf - -C "$work"
cd "$work"
go test -mod=readonly ./transport/tsubasa
go build -mod=readonly -o "$root/target/mihomo" .
