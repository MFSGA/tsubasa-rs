#!/usr/bin/env bash
# Run inside nix develop .#interop. Keep the measurements sequential.
set -euo pipefail
cd "$(dirname "$0")/.."
name=${1:?pass a batch name}
[[ "$name" =~ ^[a-z0-9-]+$ ]]
out="target/align/$name"
suite=${2:-full}
[[ "$suite" == core || "$suite" == full ]] || { echo 'Expected core or full' >&2; exit 2; }
mkdir -p target/align
mkdir "$out" # Never mix samples from different builds.
cp interop/upstream.rev "$out/"
export PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=interop GOMODCACHE="$PWD/target/go-mod"
ref=${TSUBASA_REF:-../tsubasa}
work=$(mktemp -d "$PWD/target/pair.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "$ref" archive "$(<interop/upstream.rev)" | tar -xf - -C "$work"
(cd "$work" && go build -mod=readonly -o "$OLDPWD/target/" ./cmd/tsubasa-client ./cmd/tsubasa-server)
./interop/build-streams.sh
cargo fmt --check
cargo clippy --locked --all-features --all-targets -- -D warnings
cargo test --locked
cargo test --release --locked --features transport --test transport
cargo test --locked --features transport --doc
cargo test --locked --features profiles --test profiles
python3 -B interop/profiles_schema.py
cargo build --release --locked --features transport --example async_streams
cargo build --release --locked --features profiles --example gateway
cargo build --release --locked --bins --example streams --example migrate
python3 interop/streams.py "$out/streams.csv"
python3 interop/streams.py "$out/datagrams.csv" udp
TSUBASA_TEST_TOKIO=1 python3 interop/streams.py "$out/tokio.csv"
TSUBASA_TEST_TOKIO=1 python3 interop/streams.py "$out/tokio-udp.csv" udp
python3 interop/migrate.py "$out/migration.csv"
python3 -B interop/endpoint_matrix.py "$out/app" --clients Go Rust --servers Go Rust --rounds 1
if [[ "$suite" == full ]]; then
    python3 interop/streams.py "$out/brief.csv" brief
    python3 interop/streams.py "$out/serial.csv" serial
    python3 interop/streams.py "$out/mixed.csv" mixed
    python3 interop/pressure.py "$out/pressure.csv"
    python3 interop/lanes.py "$out/lanes.csv"
    python3 interop/bursts.py "$out/bursts.csv"
    python3 interop/bursts.py "$out/quick.csv" 3 quick
    python3 interop/bursts.py "$out/pause.csv" 3 pause
    python3 interop/bursts.py "$out/rpc.csv" 3 rpc
fi
python3 interop/measure.py --handshake hybrid --cc --fec --paths 2 --output "$out/udp.json"
python3 -c 'import measure,matrix
for c,s in measure.PAIRS:
    matrix.run(c,s,cc=True,hybrid=True,fec=True,paths=2)'
if [[ "$suite" == full ]]; then
    python3 interop/profiles.py "$out/profiles.csv"
    python3 interop/link_checks.py mtu "$out/mtu.csv"
    python3 interop/discovery.py "$out/discovery.csv"
    python3 interop/discovery.py "$out/dense.csv" dense
fi
python3 interop/batch.py "$out"
