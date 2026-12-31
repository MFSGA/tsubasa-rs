# Ordinary authenticated UDP research: production readiness

Reference: AFK-in-RL/tsubasa v314.03, 9d262116bb47a0c2b657286ba4baf90e4cadc79c.
This is not a production server or a full compatible transport.

## Verified
- DATA / FRAG encoding and decoding match the reference Go frame code.
- Ordinary fragment reassembly matches the Go test driver.
- Argon2id synthetic reference vector and independent AEAD fixture match.
- Official Go crypto/frame client core successfully performed a one-shot
  ordinary authenticated UDP exchange against Rust on 127.0.0.1.
- Bounds on full-header plaintext and field count; aggregate reassembly
  memory accounting and eviction; replay-window checks.
- 31 normal tests plus 1 separately executed local Go/Rust test passed;
  formatting and Clippy checks passed.
- Four additional offline robustness tests cover short-input parsing, a
  deterministic synthetic corpus, maximum ordinary packet size, and recovery
  from repeated bounded reassembly eviction. No external traffic generated.

## Release gates not satisfied
- Independent security review of authentication, key lifecycle and resource
  exhaustion resistance; robust malformed-input and long-duration testing.
- Complete supported session lifecycle, reliability, concurrency and
  operational observability on explicitly authorized private endpoints.
- Defined configuration, authentication policy, access restrictions,
  compatibility matrix across supported versions and platforms.
- Actual unmodified official client executable interoperability with a
  full server; test above uses its official crypto/frame libraries.
- Reproducible integration checks across macOS/Linux/Windows and licensing
  review before any redistribution or production use.

## Deliberately out of this research scope
Traffic disguising, access-control bypass, third-party relay/forwarding
and external deployment. No production claim follows from local tests.
