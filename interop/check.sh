#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
ref=${TSUBASA_REF:-../tsubasa}
revision=9d262116bb47a0c2b657286ba4baf90e4cadc79c
if [[ $(git -C "$ref" rev-parse HEAD) != "$revision" ]]; then
  echo "Expected upstream v314.03 ($revision)" >&2
  exit 1
fi
mkdir -p target
work=$(mktemp -d "$root/target/reference.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "$ref" archive "$revision" | tar -xf - -C "$work"
export GOMODCACHE="$root/target/go-mod"
export GOPROXY=${GOPROXY:-https://proxy.golang.org}
(
  cd "$work"
  go mod download
  go mod verify
  export GOPROXY=off
  go test ./crypto ./internal/frame
  go build -o "$root/target/" ./cmd/tsubasa-client ./cmd/tsubasa-server
  mkdir -p cmd/oracle
  for driver in frame reassembly loopback; do
    cp "$root/interop/${driver}_oracle.go" cmd/oracle/main.go
    go build -o "$work/$driver" ./cmd/oracle
    if [[ $driver != loopback ]]; then
      "./$driver"
    fi
  done
)
cargo build --release --locked
TSUBASA_LOCAL_GO_ORACLE="$work/loopback" cargo test --locked --test go_server_loopback -- --ignored --nocapture
python3 interop/matrix.py
python3 -B interop/lifecycle.py
python3 -B interop/loss.py
python3 -B interop/phase.py
python3 -B interop/paths.py --output target/paths.json
python3 -B interop/adaptation.py --output target/adaptation.json
