# Offline Go reference checks

Reference: AFK-in-RL/tsubasa v314.03, exact commit
9d262116bb47a0c2b657286ba4baf90e4cadc79c. The upstream code remains subject
to PolyForm Noncommercial 1.0.0 and its Required Notice. No upstream
source is bundled here. The two oracle programs are independent test drivers.

Use a local, authorized, unmodified checkout of that reference commit and
Go 1.27.5. Put each driver in a separate temporary subdirectory in the
reference module and run it offline (GOPROXY=off); it uses the ordinary
internal/frame package only. No proxy or listener is started.

Observed results on macOS arm64:
GO_DATA=01000301020304616263
GO_FRAG=02000100000009000200050003030405
GO_PARSE_RUST_FIXTURES_OK
GO_REASSEMBLY_MATCHES_RUST_INPUTS

Rust: cargo test --offline (24 passed), cargo clippy --offline --all-targets
-- -D warnings passed. The upstream synthetic Argon2id vector also matches.
These are source-level ordinary frame/reassembly and KDF compatibility
checks, not complete protocol or end-to-end session interoperability.

## Ordinary authenticated client-core loopback verification

The extra oracle uses the pinned upstream crypto and frame packages.
Build it in a standalone temporary cmd directory of the reference module
with Go 1.27.5. It accepts only a numeric port on 127.0.0.1. The Rust
integration test creates one temporary loopback socket, performs the
ordinary version-2 test handshake, authenticates a fixed synthetic
datagram, sends the same application bytes back, and shuts down.

Observed on the Mac:
OFFICIAL_GO_CLIENT_CORE_LOOPBACK_ECHO_OK
1 integration test passed (0.83s); 24 normal tests passed; Clippy passed.

This is a controlled one-shot echo test, not the official client executable
as a fully functional proxy and not a deployable server. It exercises no
traffic disguise, multipath, third-party forwarding, or network policy changes.
