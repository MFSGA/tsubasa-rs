# UDP forwarding after v0.2.0

We compared [6ccf5ad](https://github.com/MFSGA/tsubasa-rs/commit/6ccf5ad8a5e01428c4a044969cbb23c921918f0f)
with [v0.2.0](https://github.com/MFSGA/tsubasa-rs/releases/tag/v0.2.0)
and [Go e06cc89](https://github.com/AFK-in-RL/tsubasa/tree/e06cc89237427763668f77b8517386c28983a465).
The relay now borrows authenticated UDP payloads, reuses one bounded
ciphertext buffer per session and polls after draining ready sockets.
The public receive API still returns owned bytes. The [stable release
measurements](../v0.2.0/README.md) cover the earlier code.

## Throughput and latency

The main comparison includes 384 trials. Each of two series ran all
four pairings with both Rust builds for eight rounds per workload.
One gateway trial measures both TCP and UDP. We reversed the order of
the three workloads in the second series. Each cell below is a median
of 16 rounds. Throughput counts verified application payload once per
round trip in Mbit/s. Latencies are round-trip times in microseconds.

| Client → server | Streams TCP | Streams UDP | UDP one path | UDP two paths with CC and FEC |
|---|---:|---:|---:|---:|
| Go → Go | 878.2 | 611.1 | 520.3 | 526.4 |
| Rust → Go | 1,348.3 | 663.2 | 604.8 | 515.6 |
| Go → Rust | 1,379.0 | 606.3 | 600.7 | 541.9 |
| Rust → Rust | 1,505.8 | 702.0 | 746.5 | 597.1 |

| Workload | Go | v0.2.0 | 6ccf5ad | vs Go | vs v0.2.0 | Rounds faster than Go |
|---|---:|---:|---:|---:|---:|---:|
| Streams TCP | 878.2 | 1,596.6 | 1,505.8 | +71.5% | -5.7% | 15/16 |
| Streams UDP | 611.1 | 668.1 | 702.0 | +14.9% | +5.1% | 15/16 |
| UDP relay, one path | 520.3 | 693.9 | 746.5 | +43.5% | +7.6% | 16/16 |
| UDP relay, two paths | 526.4 | 581.3 | 597.1 | +13.4% | +2.7% | 14/16 |

| Workload | Go p95 | Rust p95 | Go p99 | Rust p99 | p95 vs Go | p99 vs Go |
|---|---:|---:|---:|---:|---:|---:|
| Streams TCP | 188.0 | 153.4 | 236.4 | 198.6 | -18.4% | -16.0% |
| Streams UDP | 121.8 | 106.0 | 157.4 | 139.2 | -13.0% | -11.6% |
| UDP relay, one path | 89.4 | 73.8 | 116.4 | 89.4 | -17.4% | -23.2% |
| UDP relay, two paths | 108.1 | 89.0 | 142.8 | 115.1 | -17.7% | -19.4% |

The last two tables use Go at both ends or Rust at both ends.
Rust delivered higher median throughput and lower median p95 and p99
than Go in all four workloads. The comparison with v0.2.0 was mixed.
Streams TCP throughput fell 5.7%. One-path UDP throughput rose 7.6%
when comparing overall medians, but beat v0.2.0 in only 7 of 16 paired
rounds. The median of those paired changes was -1.4%. Two-path UDP
beat v0.2.0 in 10 rounds. These results give stronger evidence for
the comparison with Go than for a consistent gain over v0.2.0.

## Run-to-run variation

The [relay CSV](relays.csv) and [Streams CSV](streams.csv) include every
trial from the main comparison and 224 additional checks. Each row
records the [Linux CPU pressure](../v0.2.0/observe.py) during the trial
and how many compiler processes were visible at its end. The four-round
checks use a local build or a different driver and are reported separately.
The table below uses the same Go and Rust endpoints within each series.
Host scheduling and competing work varied. A difference between runs
cannot be attributed to the driver alone.

| Series | Driver | Workload | Median CPU pressure | Go Mbit/s | Rust Mbit/s | Go p99 µs | Rust p99 µs |
|---|---|---|---:|---:|---:|---:|---:|
| candidate | python | Streams TCP | 3.5% | 850.7 | 1,437.2 | 405.2 | 219.1 |
| repeat | python | Streams TCP | 3.5% | 962.0 | 1,724.2 | 217.2 | 171.8 |
| local | python | Streams TCP | 13.5% | 522.5 | 713.5 | 3,754.6 | 5,859.4 |
| candidate | python | Streams UDP | 3.5% | 552.2 | 631.4 | 181.2 | 214.4 |
| repeat | python | Streams UDP | 3.5% | 630.4 | 755.0 | 150.2 | 114.0 |
| local | python | Streams UDP | 13.5% | 238.2 | 138.2 | 3,205.4 | 5,048.7 |
| candidate | native | UDP relay, one path | 2.3% | 457.7 | 635.1 | 207.8 | 133.6 |
| repeat | native | UDP relay, one path | 2.0% | 560.0 | 769.0 | 99.4 | 82.0 |
| candidate | python | UDP relay, one path | 2.5% | 502.9 | 561.1 | 236.2 | 499.0 |
| local | native | UDP relay, one path | 1.6% | 556.1 | 742.4 | 108.2 | 89.8 |
| local | python | UDP relay, one path | 6.9% | 318.0 | 414.1 | 986.0 | 2,081.2 |
| candidate | native | UDP relay, two paths | 4.2% | 487.1 | 583.5 | 173.4 | 122.2 |
| repeat | native | UDP relay, two paths | 3.7% | 557.0 | 628.8 | 134.2 | 109.6 |
| candidate | python | UDP relay, two paths | 3.1% | 417.2 | 532.4 | 244.2 | 158.5 |
| local | native | UDP relay, two paths | 5.9% | 361.9 | 287.0 | 383.3 | 317.4 |
| local | python | UDP relay, two paths | 6.5% | 237.0 | 253.8 | 2,509.4 | 957.4 |

The local two-path comparison with the native driver had 20.7% lower
Rust throughput than Go. In the local Streams comparison Rust UDP
throughput fell 42.0% below Go. Even with the hosted relay binaries,
one-path p99 was more than twice Go's in the four-round Python check.
These loopback measurements do not predict performance on a WAN.

## Checks

- All 608 trials completed. They returned 11,206,656 verified UDP
  responses and 5 GiB of TCP data in total, excluding warm-up traffic.
- Across 24 [Streams tests](loss.csv), including 12 with two dropped
  packets in each direction, all 6 MiB arrived. All 24 [migration
  tests](migrate.csv) moved 16 flows twice and returned 192 MiB across
  the four pairings. Half dropped every 512th large packet in each
  direction. The Rust pair delivered 309.4 Mbit/s in those runs and the
  Go pair delivered 234.9 Mbit/s, using medians of three rounds.
- The [hosted Linux commands](https://github.com/MFSGA/tsubasa-rs/actions/runs/53055699189)
  and Go passed all four pairings with 12 payload sizes up to 65,507
  bytes, concurrent clients, restart and lifecycle checks. All 17
  [loss and delayed packet checks](../../../loss.py) passed.

## Reproduce

Run `python3 -B interop/results/main/udp-forwarding/summarize.py`
from the repository root to check the trial counts and recompute medians.
The CSV uses `before` for v0.2.0 and `after` for 6ccf5ad. Go → Go appears
in both sets. The Go control in the tables is from `after`.
The `candidate` series ran Streams, one path, then two paths. The
`repeat` series reversed that order. The `local` series used commands
built locally with the Nix packaging shell before pushing the change.
All Streams tests used locally built release gateways.

Use the [same host settings and commands](../v0.2.0/README.md#method-and-reproduction)
with v0.2.0 as the old build and 6ccf5ad as the new build.
For the main relay comparison, build the [native UDP driver](../../../README.md#cross-check-the-udp-load-generator)
and add `--native-driver target/native-udp` to both
`compare_relays.py` commands. The gateway uses the Python driver with
a separate echo process. Each protocol gets 2,048 serial 128-byte probes.
The TCP bulk transfer uses four 8 MiB streams. UDP checks 16,384 packets
of 1,200 bytes at depth 16. Each reply must match the inverted request.

The hosted Linux x86-64 archive for 6ccf5ad has SHA-256
`7dda6cf8bc54ce13b73f5a7f74291d243749b1daae1b270fd4500bfb40cb3683`.
Both builds have package version 0.2.0. Use `REVISION.txt` to identify
the tested source. The workflow left the published v0.2.0 tag unchanged.
