# Tsubasa Wire v2 research (Rust)

Independent, noncommercial research prototype for interoperability on owned or authorized networks.
Reference: AFK-in-RL/tsubasa v314.03, Go release 9d26211, public PROTOCOL.md §5:
https://github.com/AFK-in-RL/tsubasa/blob/v314.03/PROTOCOL.md

This is NOT a complete Tsubasa client or server. Ordinary frame interoperability and one authenticated local Go-core echo are verified; the official client executable and production service are not validated.
No upstream implementation has been copied. The upstream project and its source are
PolyForm Noncommercial 1.0.0; commercial integration or redistribution requires
separate license review. Do not assume an open-source license for upstream code.

Current scope: offline verified normal DATA/FRAG frames and trailing control fields;
strict bounds checks; unknown frame types preserved for inspection. No network
listener, forwarding, traffic disguising, OS route changes, or production deployment.

Acceptance gate: compare against reference version fixture bytes and conduct
authorized local Go/Rust interoperability tests before claiming support.

Offline follow-up: generation-mode FEC math (§5.5) and ordinary single-path,
phase-zero authenticated packet envelope (§4), with bounded replay detection.
The envelope requires externally supplied fresh direction keys; it is not a
handshake or a deployable transport. The wire-version compatibility target is
not yet achieved. No Go environment was found on the initial Mac PATH.

Cross-check: Apple CryptoKit independently generated the synthetic fixed-key
AES-GCM ordinary envelope fixture; Rust produces and opens the exact bytes.
Additional replay-window and multiple-erasure tests pass. This is an independent
cryptography fixture, not an official Go protocol interoperability test.
The fleet-pinned Nixpkgs provides Go 1.26.5 / 1.27rc2, below the reference
release's required Go 1.27.5. The published protocol explicitly excludes
the detailed reliable-stream layer; it cannot by itself establish full compatibility.

The offline negotiation metadata parser validates versions, capability
intersection, duplicate fields, bounds, padding and timestamp limits. It does
not establish sessions. No official Go interoperability claim is made.

Go source-level reference verification: tag v314.03 resolved to
9d262116bb47a0c2b657286ba4baf90e4cadc79c. Go 1.27.5 darwin-arm64 was
temporarily obtained and verified against the official published SHA256.
The unmodified Go frame package generated DATA / FRAG fixtures byte-for-byte
equal to the Rust output, and parsed the Rust fixtures successfully.
This is offline frame-level interoperability, not a network session.
The Argon2id derivation is checked against the upstream's independent synthetic
test vector (crypto/kdf_test.go) from that same reference.
Reference notice: Copyright 2026 AFK-in-RL (https://github.com/AFK-in-RL).

The Go reference also matched Rust reassembly output for synthetic
out-of-order, duplicate, overlapping fragments. The independently written
offline Go test drivers and observed results are saved in interop/.
Total Rust tests: 24 passing; Clippy passes. No live session handshake,
full transport, or service deployment is included.

A one-shot local server-side integration test with the official Go client
crypto/frame core (v314.03) now passes. Actual 127.0.0.1 UDP exchange:
plain Wire v2 handshake with no optional capabilities, authenticated DATA
sent from Go, and authenticated echo verified in Go. The test socket closes
after one synthetic message. Source: tests/go_server_loopback.rs;
reference-side test driver: interop/loopback_oracle.go.
This is not a complete Tsubasa server/client, does not forward traffic, and
has no external network deployment or production configuration.

Current verification: 31 normal Rust tests and one separately executed local
Go-core loopback test pass, along with formatting and Clippy. See
PRODUCTION-READINESS.md for the remaining limits.

## NixOS development

With Nix flakes enabled on x86_64-linux or aarch64-linux, run from the
repository root:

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
Update Rust independently with `nix flake update rust-overlay`.
