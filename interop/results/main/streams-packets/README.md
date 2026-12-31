# Streams packet assembly on Linux

[0aab635](https://github.com/MFSGA/tsubasa-rs/commit/0aab6355c8691ff89318010dc1bbca5157ae5156)
builds Streams frames in their final packet buffer. After sealing, the
send queue can release the plaintext. It retains the packet number,
encrypted bytes and the metadata needed to account for successful
writes. The public API and packet format are unchanged.

This report compares the development build with the
[v0.2.0 release](https://github.com/MFSGA/tsubasa-rs/releases/tag/v0.2.0)
and [upstream Go e06cc89](https://github.com/AFK-in-RL/tsubasa/tree/e06cc89237427763668f77b8517386c28983a465)
on a shared NixOS x86-64 host. Both Rust builds report version 0.2.0.
Check `REVISION.txt` in each archive to distinguish them.

## Comparison with Go and the release

Each number is a median of eight rounds. Throughput counts verified
application payload in one direction during a full round trip in Mbit/s.
Latency is the round-trip time for a 128-byte request in microseconds.
Each client and server ran as a separate process. The two paths connect
to the same loopback address with congestion control and FEC enabled.

| Client → server | Streams TCP | Streams UDP | UDP one path | UDP two paths |
|---|---:|---:|---:|---:|
| Go → Go | 987.7 | 620.8 | 554.3 | 558.7 |
| Rust → Go | 1,398.5 | 672.9 | 649.9 | 531.9 |
| Go → Rust | 1,371.8 | 649.5 | 641.9 | 560.2 |
| Rust → Rust | 1,620.7 | 746.8 | 764.2 | 622.8 |

| Workload | Go | v0.2.0 | 0aab635 | vs Go | vs v0.2.0 | Rounds faster than Go |
|---|---:|---:|---:|---:|---:|---:|
| Streams TCP | 987.7 | 1,495.2 | 1,620.7 | +64.1% | +8.4% | 8/8 |
| Streams UDP | 620.8 | 726.3 | 746.8 | +20.3% | +2.8% | 8/8 |
| UDP relay, one path | 554.3 | 770.3 | 764.2 | +37.9% | -0.8% | 8/8 |
| UDP relay, two paths | 558.7 | 617.1 | 622.8 | +11.5% | +0.9% | 7/8 |

| Workload | Go p95 | Rust p95 | Go p99 | Rust p99 | p95 vs Go | p99 vs Go |
|---|---:|---:|---:|---:|---:|---:|
| Streams TCP | 184.8 | 144.4 | 223.2 | 165.9 | -21.8% | -25.7% |
| Streams UDP | 112.0 | 99.0 | 132.4 | 116.6 | -11.7% | -12.0% |
| UDP relay, one path | 79.4 | 63.6 | 101.7 | 76.2 | -20.0% | -25.1% |
| UDP relay, two paths | 104.0 | 84.2 | 133.2 | 103.2 | -19.1% | -22.5% |

The last two tables compare the same implementation at both ends.
The Rust pair had higher throughput in 31 of 32 workload comparisons
with Go. Its p95 and p99 medians were lower in all four workloads.
Against v0.2.0 the clearest gain was in Streams TCP. The two relay
rates changed by less than 1% in either direction. Streams TCP and UDP
p95 increased by 2.0% and 1.6% respectively. Median process CPU times
in the combined Streams trial were 410 ms on the Rust client and 425 ms
on the Rust server, compared with 605 and 700 ms for Go.

The mixed pairs also completed every request. A Rust client and Go
server delivered 531.9 Mbit/s on two paths, below the Go pair's 558.7.

## Effect of changing packet assembly

A separate eight-round series isolates the change from
[6ccf5ad](../udp-forwarding/README.md). Compared with that build,
TCP throughput rose 2.9% and UDP throughput fell 3.1%. Both p99 times
fell slightly. Compare builds within a series. The observed rates varied
even for identical binaries across series.

| Workload | 6ccf5ad | 0aab635 | Change | Old p95 | New p95 | Old p99 | New p99 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Streams TCP | 1,853.0 | 1,907.3 | +2.9% | 142.5 | 138.6 | 166.5 | 164.7 |
| Streams UDP | 738.6 | 715.6 | -3.1% | 100.2 | 99.3 | 121.4 | 119.2 |

## Chimera and Mihomo

The application test linked `0aab635` into local builds of
[Chimera Client](https://github.com/MFSGA/Chimera_Client/tree/6596f73a1058ab0252fd16621bdfee6b52c42f9f)
and [Chimera Server](https://github.com/MFSGA/Chimera_Server/tree/46d0d812fb378ea5256e8cc95370fd055914036e).
The integration branches still pin `6037231`. We used a local Cargo
override for the experiment. Their lockfiles, schemas and examples also
passed the [profile check](../../../consumer_profiles.py) at that pin.

All 16 client and server combinations passed three rounds. The table
shows the medians for selected pairs. The [48 raw trials](applications.csv)
include every pairing with [Mihomo b461ca1](https://github.com/MetaCubeX/mihomo/tree/b461ca187cddd6420d7a36da48a974db03155c73).
These shorter tests used 128 serial requests per protocol, four 2 MiB
TCP streams and 1,024 bulk UDP messages. They used separate load and
echo processes with no CPU pinning.

| Client → server | TCP Mbit/s | TCP p99 µs | UDP Mbit/s | UDP p99 µs |
|---|---:|---:|---:|---:|
| Go → Go | 767.5 | 237.9 | 664.2 | 180.4 |
| Go → Chimera | 1,211.6 | 213.1 | 456.6 | 137.3 |
| Rust → Rust | 1,461.9 | 165.8 | 680.0 | 110.6 |
| Rust → Chimera | 1,430.5 | 227.9 | 442.2 | 150.1 |
| Chimera → Go | 981.3 | 205.2 | 419.8 | 147.9 |
| Chimera → Rust | 1,497.9 | 184.9 | 405.5 | 141.8 |
| Chimera → Chimera | 1,296.2 | 199.9 | 384.2 | 154.2 |
| Chimera → Mihomo | 498.4 | 237.3 | 400.1 | 191.8 |
| Mihomo → Chimera | 680.1 | 222.4 | 394.1 | 177.8 |
| Mihomo → Mihomo | 430.0 | 248.8 | 519.1 | 187.2 |

Chimera → Chimera UDP throughput was below Go → Go. Chimera includes a
SOCKS5 client interface and server routing rules, so this matrix measures
the complete application path. All four [oversize checks](oversize.csv)
discarded the 4 KiB response and returned two subsequent short responses
on the same association. Both sample configurations passed their native
checks. In isolated IPv4 and IPv6 runs, TCP and UDP worked on port 9000
before and after a blocked request. No traffic reached port 9001.

## Coverage and reproduction

The [Streams](streams.csv) and [relay](relays.csv) files contain all 256
transport trials, covering 4 GiB of TCP data and 4,718,592 verified UDP
responses. `baseline` identifies the Rust build in the `before` rows.
The `after` rows use 0aab635 and include a new Go → Go control. Each
round alternates the order of the two builds. CPU pressure is recorded
for each trial. These loopback results cannot establish WAN performance.

- [24 loss cases](loss.csv) returned 6 MiB with 48 large packets dropped.
  [24 migration cases](migration.csv) returned 192 MiB over 16 concurrent
  flows with two session switches per trial. With every 512th large packet
  dropped in each direction, median throughput was 332.0 Mbit/s for Rust
  and 246.5 Mbit/s for Go across three rounds.
- The [four native builds](https://github.com/MFSGA/tsubasa-rs/actions/runs/53058087425)
  and [interoperability job](https://github.com/MFSGA/tsubasa-rs/actions/runs/53058080753)
  passed. We verified the hashes and revisions of all four archives.
  The Linux x86-64 archive SHA-256 was
  `9db2871da9218c010803169726acaa747a4fa788f8a18dcf44b679b07cd7f0ca`.
  The hosted Linux commands and Go passed all four 12-size payload and
  restart tests, four lifecycle tests and all 17 loss checks.
- Follow the [Linux setup](../v0.2.0/README.md#method-and-reproduction)
  with the revisions above. The gateway runs use 2,048 serial samples,
  four concurrent 8 MiB TCP streams and 16,384 bulk UDP packets. For the
  standalone commands add the [native UDP driver](../../../README.md#cross-check-the-udp-load-generator)
  to both relay runs with the same serial and bulk counts. Keep the
  driver on CPUs 0–3, the client on 4 and 6 and the server on 5 and 7.
- For the [application matrix](../../../README.md#chimera-endpoints)
  use the [Chimera build settings](../chimera-linux/README.md#reproduce),
  three rounds, `--separate-target` and `--check-oversize`. In disposable
  checkouts, point `tsubasa-wire-research` in
  `[patch."https://github.com/MFSGA/tsubasa-rs.git"]` to the selected Rust
  checkout and update only the local Cargo locks before building.
