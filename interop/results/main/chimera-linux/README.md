# Linux Streams with batching in Rust and Chimera

All 16 client / server combinations completed three independent rounds.
The destination transformed every payload. The driver checked 384 MiB
of bulk TCP replies and 55,296 UDP replies across 48 fresh process pairs.
These are application-level observations on one Linux machine.

## Results

Each linked row contains the three samples. [Summary CSV](summary.csv)
includes p50, p95 and p99 RTT, CPU time and peak resident memory. Each
table entry is the median of its column across the three rounds. RTT
excludes session setup. The last column is a separate five-byte exchange
after the local listener opened. A lazy client can include password
derivation and authentication in this time. A preconnected client may do
the same work before the timer starts.

| Client → server | TCP Mbit/s | TCP p95 ms | UDP Mbit/s | UDP p95 ms | First ms |
|---|---:|---:|---:|---:|---:|
| [Go → Go](Go-Go.csv) | 916.589 | 0.1893 | 516.750 | 0.1302 | 0.937 |
| [Go → Rust](Go-Rust.csv) | 670.948 | 0.1713 | 506.549 | 0.0952 | 0.814 |
| [Go → Mihomo](Go-Mihomo.csv) | 472.809 | 0.1915 | 499.288 | 0.1237 | 0.931 |
| [Go → Chimera](Go-Chimera.csv) | 608.690 | 0.1747 | 398.194 | 0.1151 | 0.759 |
| [Rust → Go](Rust-Go.csv) | 639.346 | 0.1684 | 531.115 | 0.1016 | 0.742 |
| [Rust → Rust](Rust-Rust.csv) | 664.576 | 0.1365 | 569.554 | 0.0974 | 0.583 |
| [Rust → Mihomo](Rust-Mihomo.csv) | 571.789 | 0.1840 | 499.451 | 0.1126 | 0.765 |
| [Rust → Chimera](Rust-Chimera.csv) | 623.740 | 0.1530 | 450.307 | 0.1147 | 0.635 |
| [Mihomo → Go](Mihomo-Go.csv) | 600.533 | 0.1969 | 488.317 | 0.1482 | 51.989 |
| [Mihomo → Rust](Mihomo-Rust.csv) | 573.258 | 0.1701 | 462.706 | 0.1284 | 50.649 |
| [Mihomo → Mihomo](Mihomo-Mihomo.csv) | 437.953 | 0.1949 | 441.926 | 0.1454 | 58.121 |
| [Mihomo → Chimera](Mihomo-Chimera.csv) | 574.486 | 0.2031 | 366.837 | 0.1558 | 59.472 |
| [Chimera → Go](Chimera-Go.csv) | 604.811 | 0.1808 | 379.583 | 0.1544 | 112.548 |
| [Chimera → Rust](Chimera-Rust.csv) | 592.865 | 0.1762 | 352.007 | 0.1484 | 111.182 |
| [Chimera → Mihomo](Chimera-Mihomo.csv) | 539.473 | 0.2022 | 372.207 | 0.1595 | 107.331 |
| [Chimera → Chimera](Chimera-Chimera.csv) | 606.433 | 0.1723 | 351.055 | 0.1287 | 106.314 |

The Rust → Rust TCP rate ranged from 611.673 to 693.357 Mbit/s.
Chimera → Chimera ranged from 304.650 to 663.841 Mbit/s. These short
loopback runs do not predict performance on a WAN. Go uses its normal
scheduler. The Rust gateway uses one Tokio I/O thread per process.
Mihomo and Chimera clients add a local SOCKS5 hop and host routing.

The [previous application run](../chimera/README.md) used the same
workload with an earlier Rust transport. Neither application run set CPU
affinity. For a comparison that alternates versions on fixed cores and
doubles the TCP transfer size, see the
[Linux gateway benchmark](../README.md#linux-streams-batching).

## Reproduce

Use the [application matrix instructions](../../../README.md#chimera-endpoints)
with the following revisions. The Go and Rust endpoints are fixed-target
Streams gateways. The downloadable command-line preview uses UDP packet
mode and has [separate coverage](../../../../PRODUCTION-READINESS.md).

| Endpoint | Source |
|---|---|
| Go | [AFK-in-RL/tsubasa e06cc89](https://github.com/AFK-in-RL/tsubasa/tree/e06cc89237427763668f77b8517386c28983a465) |
| Rust gateway and transport dependency | [tsubasa-rs 6037231](https://github.com/MFSGA/tsubasa-rs/tree/6037231bf60d500acd0edd702965bd8e25e5a9fc) |
| Mihomo | [MetaCubeX/mihomo b461ca1](https://github.com/MetaCubeX/mihomo/tree/b461ca187cddd6420d7a36da48a974db03155c73) |
| Chimera Client | [6596f73](https://github.com/MFSGA/Chimera_Client/tree/6596f73a1058ab0252fd16621bdfee6b52c42f9f) |
| Chimera Server | [46d0d81](https://github.com/MFSGA/Chimera_Server/tree/46d0d812fb378ea5256e8cc95370fd055914036e) |

The host ran x86-64 NixOS on an AMD Ryzen 7 5800. We used Go 1.27.5 and
Rust 1.101.0 for the two fixtures. Both Chimera builds used Rust 1.100.1.
For Chimera, use the [release commands](../../../../docs/chimera.md)
with these environment variables.

```sh
export CARGO_PROFILE_RELEASE_OPT_LEVEL=3 CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_DEBUG=0
```

Each round used 128 serial 128-byte TCP exchanges and the same number on
UDP. Bulk TCP used four simultaneous 2 MiB streams. Bulk UDP sent 1,024
messages of 1,200 bytes with up to 16 outstanding. The rate counts the
verified payload in one direction divided by the full echo duration.
The driver did not retry application requests. CPU time starts after the
initial exchange. The high-water mark includes startup.

## Additional checks

- In a [separate run](oversize.csv), each server discarded a 4 KiB UDP
  reply with the QUIC fixed bit set. Two small replies still arrived on
  the same association. This does not imply lossless UDP.
- The [sample check](../../../chimera_samples.py) exercised the packaged
  YAML and JSON with a fresh password in an isolated network namespace.
  It repeated the test with an IPv6 transport and destination. Both
  endpoints passed TCP and UDP on port 9000 before and after a request to
  port 9001. Neither blocked socket saw traffic during the observation.
- Both Cargo locks, the copied schemas and sample objects matched the
  transport revision. Each application accepted its sample. Client tests
  covered four enabled cases and one disabled case. Server tests covered
  eight enabled cases and one disabled case. These included shared session
  reset, routing, accounting and rebinding after shutdown.
- Both workspaces passed formatting and the normal application check with
  `tsubasa` enabled. Clippy ran with `--all-targets --all-features -- -D warnings`
  for `clash-lib` and the server workspace. The checks did not cover
  every host feature combination or other operating systems.
