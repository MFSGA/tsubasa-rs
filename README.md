# tsubasa-rs

English · [简体中文](README.zh-CN.md) · [日本語](README.ja.md)

An independent Rust implementation of [Tsubasa](https://github.com/AFK-in-RL/tsubasa)
Wire v2 for noncommercial use. Two command-line programs relay UDP.
The library also multiplexes reliable byte streams and best-effort UDP
flows over authenticated sessions. Applications own target authorization,
routing and dialing.

| Interface | Use it for |
|---|---|
| `tsubasa-client` and `tsubasa-server` | Forward datagrams to a fixed UDP endpoint |
| [Tokio adapter](docs/tokio.md) | Open `AsyncRead` / `AsyncWrite` streams and UDP flows, or accept them with a user identity |
| [Configuration profiles](docs/profiles.md) | Validate Mihomo-compatible proxy and listener objects with JSON Schema |
| [Chimera integration](docs/chimera.md) | Use TCP and UDP Streams with Chimera Client (enabled by default in the CLI) and the `tsubasa` feature on Chimera Server |
| `session::StreamPeer` | Manage a peer, stream token, path changes and session replacement |
| `streams::Connection` | Drive a socket loop with explicit queue, pacing and flow control |
| [Interoperability suite](interop/README.md) | Compare Go, Rust, Mihomo and Chimera clients and servers |

The implementation supports hybrid handshakes, short headers and reports,
adaptive FEC, link sizing and multipath scheduling. The reference is
[Go main at e06cc89](https://github.com/AFK-in-RL/tsubasa/commit/e06cc89237427763668f77b8517386c28983a465).
This is experimental software. See [coverage and limits](PRODUCTION-READINESS.md)
before using it. TUN is outside the project's scope.

## Download the UDP relay

Download the [latest stable release](https://github.com/MFSGA/tsubasa-rs/releases/latest)
for [Linux x86_64][linux-x64], [Linux ARM64][linux-arm],
[Windows x86_64][windows] or [Apple Silicon][macos].
Each archive includes both commands, [setup instructions](docs/QUICKSTART.md),
the source revision and license notices. Verify it against [SHA256SUMS][hashes].
The Linux binaries are static. Windows executables lack Authenticode
signatures and macOS binaries have not been notarized.
The commands forward UDP to one fixed destination. For multiplexed TCP
and UDP Streams, use the library or build the [Chimera adapters](docs/chimera.md)
from source.

[linux-x64]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-linux-x86_64.tar.gz
[linux-arm]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-linux-arm64.tar.gz
[windows]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-windows-x86_64.zip
[macos]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/tsubasa-rs-macos-arm64.tar.gz
[hashes]: https://github.com/MFSGA/tsubasa-rs/releases/latest/download/SHA256SUMS

The [build workflow](.github/workflows/binaries.yml) checks seven UDP
payload sizes on each platform and uploads build artifacts.
In [Publish stable release](https://github.com/MFSGA/tsubasa-rs/actions/workflows/release.yml),
select `master` and choose `patch` (default), `minor`, `major` or `exact`.
Enter a version only for `exact`. Check **Preview only** to see the next
version without publishing. Otherwise the workflow updates both Cargo files
and publishes after testing. Pushes never publish. See the [release guide](docs/releases.md).

## Try the UDP relay

Build with `cargo build --release --locked`. Set the same nonempty
`TSUBASA_PASSWORD` in both terminals using a secret from your environment.
Provide a UDP service on `127.0.0.1:9000`. Start the server first.

```sh
target/release/tsubasa-server -listen 127.0.0.1:15300 -upstream 127.0.0.1:9000 -hybrid -cc -fec
```

In a second terminal start the client. Send datagrams to
`127.0.0.1:15301` from a single application socket.

```sh
target/release/tsubasa-client -listen 127.0.0.1:15301 -server 127.0.0.1:15300 -hybrid -cc -fec
```

## Embed the transport

The Cargo package is `tsubasa-wire-research`. Enable the optional
`transport` feature for [Tokio](docs/tokio.md). Read the
[transport guide](docs/transport.md) and the examples for
[streams](examples/streams.rs), [migration](examples/migrate.rs) and
[packet limits](examples/limits.rs). The examples use fixed test keys
on loopback. Give each service its own credentials and enforce access
policy before opening a destination.

## Verify interoperability

The [v0.2.0 Linux report](interop/results/main/v0.2.0/README.md) compares
v0.2.0, v0.1.0 and upstream Go using published UDP commands and Streams
gateways built from the corresponding tags. It includes 32 rounds per
pairing, raw data and the p99 latency increase during concurrent builds.

The [current report](interop/results/main/README.md) includes raw results
for Go → Go, Rust → Go, Go → Rust and Rust → Rust. It measures payload
throughput, RTT percentiles, loss recovery and active transfers across
session changes. The [Streams report](interop/results/main/chimera-linux/README.md)
also covers all 16 client and server pairings with Mihomo and Chimera.
The tests use loopback, with controlled impairments in selected workloads.
Real networks can have different bottlenecks, loss patterns and latency.

```sh
git clone --no-checkout https://github.com/AFK-in-RL/tsubasa.git ../tsubasa
git -C ../tsubasa switch --detach "$(cat interop/upstream.rev)"
nix develop .#interop -c ./interop/batch.sh first-run core
```

CI compares the [reference pin](interop/upstream.rev) with the upstream
branch on protocol changes, pull requests and manual runs. For a new revision,
review its changes, update the pin and run the
[comparison suite](interop/README.md) before adopting it. The check
does not modify branches.

## NixOS development

With Nix flakes enabled on x86_64-linux or aarch64-linux, run from the
repository root.

```sh
nix develop
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

The shell provides Rust 1.101.0, Cargo, rustfmt, Clippy, a C linker and
standard library sources via `RUST_SRC_PATH`. The first run may download
Nix packages and Cargo dependencies. For a single command, use
`nix develop -c cargo test --locked`. With direnv and nix-direnv installed,
review `.envrc` and run `direnv allow` once for automatic shell loading.

The optional Go loopback test stays ignored by default. It requires a
separately built Go 1.27.5 reference executable as described in
[interop/README.md](interop/README.md). Run `nix develop .#interop` for the same Rust toolchain plus Go 1.27.5.
Outside Nix, rustup uses the same release via `rust-toolchain.toml`.
When updating Rust, run `nix flake update rust-overlay` and set the
channel in that file to the version reported by `nix develop -c rustc -V`.

## Acknowledgements and license

Thanks to [AFK-in-RL and the Tsubasa contributors](https://github.com/AFK-in-RL/tsubasa)
for publishing the [protocol](https://github.com/AFK-in-RL/tsubasa/blob/e06cc89237427763668f77b8517386c28983a465/PROTOCOL.md)
and Go reference implementation. This repository is maintained independently.

The project uses the same [PolyForm Noncommercial License 1.0.0](LICENSE)
as upstream. Read the terms and keep the [required notice](NOTICE)
with redistributed copies.

Required Notice: Copyright 2026 AFK-in-RL (https://github.com/AFK-in-RL)
