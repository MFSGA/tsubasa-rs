# Tsubasa Streams in Chimera, Go, Rust and Mihomo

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
| [Go → Go](Go-Go.csv) | 693.083 | 0.2304 | 469.959 | 0.1299 | 1.980 |
| [Go → Rust](Go-Rust.csv) | 323.531 | 0.1908 | 452.710 | 0.1165 | 1.620 |
| [Go → Mihomo](Go-Mihomo.csv) | 495.671 | 0.2287 | 414.227 | 0.1722 | 1.472 |
| [Go → Chimera](Go-Chimera.csv) | 351.402 | 0.2046 | 387.767 | 0.1161 | 0.907 |
| [Rust → Go](Rust-Go.csv) | 450.351 | 0.1964 | 438.556 | 0.1333 | 1.540 |
| [Rust → Rust](Rust-Rust.csv) | 404.162 | 0.1710 | 480.555 | 0.1200 | 0.600 |
| [Rust → Mihomo](Rust-Mihomo.csv) | 479.516 | 0.1831 | 484.193 | 0.1494 | 0.979 |
| [Rust → Chimera](Rust-Chimera.csv) | 177.723 | 0.1740 | 376.130 | 0.1314 | 0.782 |
| [Mihomo → Go](Mihomo-Go.csv) | 504.062 | 0.2181 | 404.362 | 0.1731 | 77.237 |
| [Mihomo → Rust](Mihomo-Rust.csv) | 266.150 | 0.2096 | 412.388 | 0.1620 | 76.332 |
| [Mihomo → Mihomo](Mihomo-Mihomo.csv) | 366.124 | 0.2199 | 410.485 | 0.1840 | 80.241 |
| [Mihomo → Chimera](Mihomo-Chimera.csv) | 226.335 | 0.2485 | 338.251 | 0.1506 | 78.392 |
| [Chimera → Go](Chimera-Go.csv) | 394.183 | 0.2250 | 345.460 | 0.1728 | 151.393 |
| [Chimera → Rust](Chimera-Rust.csv) | 276.416 | 0.1663 | 366.953 | 0.1298 | 133.285 |
| [Chimera → Mihomo](Chimera-Mihomo.csv) | 383.520 | 0.2003 | 383.625 | 0.1322 | 148.305 |
| [Chimera → Chimera](Chimera-Chimera.csv) | 156.436 | 0.1744 | 329.916 | 0.1355 | 132.463 |

Go → Go had the highest TCP throughput in this run. The Rust → Rust TCP
rate varied from 189.029 to 490.095 Mbit/s. Chimera → Chimera ranged
from 143.782 to 234.123 Mbit/s. Three short runs cannot predict WAN
throughput or isolate the cost of a protocol decision. The Rust gateway
uses one Tokio I/O thread per process. Go uses its normal scheduler.
Mihomo and Chimera clients add a local SOCKS5 hop and host routing.

## Reproduce

Use the [application matrix instructions](../../../README.md#chimera-endpoints)
with the following revisions. The Go and Rust endpoints are fixed-target
Streams gateways. The downloadable command-line preview uses UDP packet
mode and has [separate coverage](../../../../PRODUCTION-READINESS.md).

| Endpoint | Source |
|---|---|
| Go | [AFK-in-RL/tsubasa e06cc89](https://github.com/AFK-in-RL/tsubasa/tree/e06cc89237427763668f77b8517386c28983a465) |
| Rust gateway and transport dependency | [tsubasa-rs 507f7cc](https://github.com/MFSGA/tsubasa-rs/tree/507f7ccf84c5b2e5f3dd046e4e534403f071532e) |
| Mihomo | [MetaCubeX/mihomo b461ca1](https://github.com/MetaCubeX/mihomo/tree/b461ca187cddd6420d7a36da48a974db03155c73) |
| Chimera Client | [62b6245](https://github.com/MFSGA/Chimera_Client/tree/62b624536e343426654753d6d2064aae26c602d1) |
| Chimera Server | [8d39518](https://github.com/MFSGA/Chimera_Server/tree/8d395187f21a77c873ad8d23d1885564ca9551ed) |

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
