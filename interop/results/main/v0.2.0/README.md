# Tsubasa v0.2.0 on Linux loopback

We tested the [v0.2.0 release](https://github.com/MFSGA/tsubasa-rs/releases/tag/v0.2.0),
[v0.1.0](https://github.com/MFSGA/tsubasa-rs/releases/tag/v0.1.0) and
[upstream Go e06cc89](https://github.com/AFK-in-RL/tsubasa/tree/e06cc89237427763668f77b8517386c28983a465)
on one x86-64 host. The standalone UDP commands came directly from
the two public archives. We built the Streams gateways separately from
the corresponding tags. **Rust delivered higher median throughput and
lower p95 latency in all four workloads.** One-path UDP p99 was 11.0%
higher for Rust, even though Rust had lower p99 in 19 of the 32 rounds.

## Throughput and latency

Throughput is verified application payload in Mbit/s, counting one
direction during a full round trip. Latency is the round-trip time (RTT)
of a 128-byte request. Each cell shows the median of 32 rounds across
four series of eight. The first three columns of numbers use the same
language at both ends. Positive RTT changes mean longer delays.

| Workload | v0.1.0 | v0.2.0 | Go | Throughput vs v0.1.0 | Throughput vs Go | p95 vs Go | p99 vs Go |
|---|---:|---:|---:|---:|---:|---:|---:|
| Streams TCP | 594.1 | 1,510.8 | 812.4 | +154.3% | +86.0% | -24.7% | -37.7% |
| Streams UDP | 497.3 | 676.0 | 576.0 | +35.9% | +17.4% | -12.8% | -19.6% |
| UDP relay, one path | 288.6 | 570.6 | 435.4 | +97.7% | +31.0% | -5.4% | +11.0% |
| UDP relay, two paths with CC and FEC | 379.5 | 485.7 | 407.4 | +28.0% | +19.2% | -23.8% | -47.2% |

The percentages above compare overall medians. The counts below compare
v0.2.0 to Go within each round. A win by a small margin and a win by a
large margin count equally. Each trial starts fresh processes. Test
order, CPU scheduling and competing tasks can affect individual rounds.

| Workload | Higher throughput | Lower p95 | Lower p99 |
|---|---:|---:|---:|
| Streams TCP | 27/32 | 27/32 | 25/32 |
| Streams UDP | 26/32 | 25/32 | 22/32 |
| UDP relay, one path | 29/32 | 22/32 | 19/32 |
| UDP relay, two paths with CC and FEC | 25/32 | 27/32 | 23/32 |

### Streams gateway

| Client → server | TCP Mbit/s | TCP p95 µs | TCP p99 µs | UDP Mbit/s | UDP p95 µs | UDP p99 µs |
|---|---:|---:|---:|---:|---:|---:|
| Go → Go | 812.4 | 209.3 | 308.8 | 576.0 | 126.5 | 169.9 |
| Rust → Go | 1,168.7 | 186.3 | 228.5 | 606.4 | 121.1 | 160.3 |
| Go → Rust | 1,316.3 | 180.9 | 237.5 | 604.1 | 114.4 | 153.0 |
| Rust → Rust | 1,510.8 | 157.7 | 192.5 | 676.0 | 110.3 | 136.6 |

After the initial request, median process CPU time for the combined
TCP and UDP trial was 450 ms on the client and 465 ms on the server for
Rust, compared with 675 and 745 ms for Go.

### Fixed-target UDP commands

Both workloads use the hybrid handshake with client calibration disabled.
The two-path workload enables congestion control (CC) and forward error
correction (FEC) on both endpoints. The two paths lead to the same
loopback address.

| Client → server | One path Mbit/s | p95 µs | p99 µs | Two paths Mbit/s | p95 µs | p99 µs |
|---|---:|---:|---:|---:|---:|---:|
| Go → Go | 435.4 | 115.7 | 178.4 | 407.4 | 147.9 | 286.7 |
| Rust → Go | 474.6 | 118.5 | 186.2 | 460.2 | 116.4 | 163.9 |
| Go → Rust | 420.9 | 124.5 | 292.0 | 439.3 | 131.3 | 178.3 |
| Rust → Rust | 570.6 | 109.4 | 198.1 | 485.7 | 112.7 | 151.5 |

In the one-path test the Go client with a Rust server delivered
420.9 Mbit/s, below the Go pair's 435.4 Mbit/s. Both mixed pairs had
higher one-path p99 than the Go pair.

## CPU contention and repeatability

The machine was also building unrelated software. **All four series
are included**, including trials run during CPU contention. In the first
series Rust's one-path p99 was 688 µs, compared with 237 µs for Go.
In the second, Rust's two-path p99 reached 2,052 µs, compared with
1,470 µs for Go. The competing load varied while testing. These numbers
cannot isolate its effect. They show why a higher throughput does not
guarantee lower latency on a shared host.

| Series | Workload | Median CPU pressure | Flagged out of 64 | Go Mbit/s | Rust Mbit/s | Go p99 µs | Rust p99 µs |
|---|---|---:|---:|---:|---:|---:|---:|
| 1 | Streams TCP | — | — | 834.1 | 1,467.3 | 277.4 | 188.8 |
| 2 | Streams TCP | 49.3% | 64 | 287.2 | 511.8 | 2,125.2 | 2,260.3 |
| 3 | Streams TCP | 4.2% | 4 | 839.2 | 1,551.7 | 536.3 | 187.5 |
| 4 | Streams TCP | 3.9% | 12 | 997.1 | 1,802.6 | 222.4 | 163.2 |
| 1 | Streams UDP | — | — | 598.2 | 694.2 | 151.5 | 128.2 |
| 2 | Streams UDP | 49.3% | 64 | 121.6 | 163.9 | 2,531.0 | 1,859.5 |
| 3 | Streams UDP | 4.2% | 4 | 560.5 | 681.7 | 191.0 | 148.6 |
| 4 | Streams UDP | 3.9% | 12 | 655.5 | 730.0 | 128.0 | 107.9 |
| 1 | UDP relay, one path | — | — | 344.8 | 499.3 | 237.0 | 688.3 |
| 2 | UDP relay, one path | 2.5% | 23 | 505.2 | 637.6 | 142.8 | 112.0 |
| 3 | UDP relay, one path | 2.5% | 58 | 382.4 | 527.4 | 256.0 | 223.8 |
| 4 | UDP relay, one path | 2.8% | 41 | 489.9 | 750.5 | 123.4 | 90.8 |
| 1 | UDP relay, two paths with CC and FEC | — | — | 468.3 | 546.9 | 217.5 | 130.3 |
| 2 | UDP relay, two paths with CC and FEC | 40.0% | 64 | 146.7 | 185.9 | 1,469.6 | 2,051.9 |
| 3 | UDP relay, two paths with CC and FEC | 3.5% | 23 | 392.2 | 501.3 | 326.4 | 159.2 |
| 4 | UDP relay, two paths with CC and FEC | 4.2% | 36 | 474.1 | 599.1 | 140.8 | 125.7 |

We began recording CPU pressure in series 2. Each interval spans a
trial, including setup and teardown. Pressure is the change in the
Linux `some` counter in `/proc/pressure/cpu` divided by elapsed wall
time in the same units. We flagged intervals over 10% or ending with
a visible process matching a [short list of Rust and C build tools](observe.py).
The list does not detect every build. The pressure counter covers all
tasks on the host, including the benchmark. A dash means no reading.
TCP and UDP in Streams share a trial and its pressure reading.

No measured series ran all three workloads without a flag. We used the
same number of rounds from every series. No trials were filtered by
pressure, process count, speed or latency. The CSV files retain the
series and round number for each measurement.

| Workload | v0.1.0 | v0.2.0 | Overall medians | Eight-round medians |
|---|---|---|---|---|
| Streams | [Before](streams/before.csv) | [After](streams/after.csv) | [Overall](streams/summary.csv) | [By series](streams/by-series.csv) |
| One path | [Before](single/before.csv) | [After](single/after.csv) | [Overall](single/summary.csv) | [By series](single/by-series.csv) |
| Two paths | [Before](dual/before.csv) | [After](dual/after.csv) | [Overall](dual/summary.csv) | [By series](dual/by-series.csv) |

## Interoperability beyond the benchmark

We ran all four client and server combinations with the downloaded
v0.2.0 Linux commands and Go using two paths, CC, FEC and the hybrid
handshake. All four passed [12 payload sizes](../../../matrix.py) up to
65,507 bytes, concurrent senders and restart. The same programs passed
all four [lifecycle checks](../../../lifecycle.py) and all 17
[loss tests](../../../loss.py).

### Application tests

All 16 client and server combinations of the v0.2.0 Rust gateway, upstream
Go, [Mihomo](endpoints/mihomo.rev) and the
[Chimera builds](../chimera-linux/README.md#reproduce) passed three
times. The two Chimera applications still use transport revision
`6037231`. They exercised the new gateway over the wire. We checked their
schemas, lockfiles and sample configurations separately.

The [48 trials](endpoints/trials.csv) returned 384 MiB of bulk TCP data
and 55,296 UDP replies. The [summary](endpoints/summary.csv) uses the
shorter application test from the [endpoint matrix](../../../README.md#chimera-endpoints).
Each of four [oversized UDP checks](endpoints/oversize.csv) dropped a
4 KiB reply, then delivered both short replies on the same association.

We then rebuilt both applications in separate local checkouts with
v0.2.0 as their transport. All 48 [trials](linked/trials.csv) and four
[oversized reply checks](linked/oversize.csv) passed again. The two
shipped examples passed their native configuration checks. In isolated
IPv4 and IPv6 tests both TCP and UDP worked on port 9000 before and after
a denied request. Neither blocked socket on port 9001 saw traffic.

The [second matrix](linked/summary.csv) used three rounds of 128 serial
requests per protocol, four concurrent 2 MiB TCP transfers and 1,024
bulk UDP requests. The driver and echo target used separate processes
without CPU pinning. The table includes the Go and Rust controls and
selected Chimera pairings. Interpret these numbers within this run.
Chimera uses SOCKS5 on the client and applies routing rules on the
server. The Go and Rust fixtures have a fixed destination.

| Client → server | TCP Mbit/s | TCP p95 µs | UDP Mbit/s | UDP p95 µs |
|---|---:|---:|---:|---:|
| Go → Go | 819.8 | 198.0 | 664.6 | 109.3 |
| Rust → Rust | 1,691.9 | 136.4 | 789.2 | 100.5 |
| Chimera → Go | 863.3 | 191.9 | 391.7 | 164.6 |
| Go → Chimera | 1,033.9 | 198.7 | 449.9 | 122.5 |
| Chimera → Rust | 1,451.0 | 175.8 | 386.5 | 127.8 |
| Rust → Chimera | 1,392.7 | 155.4 | 510.7 | 104.5 |
| Chimera → Chimera | 1,308.9 | 179.7 | 376.9 | 138.2 |

Chimera → Chimera delivered higher TCP throughput than Go → Go. It had
lower UDP throughput and higher UDP p95. These application measurements
include more than the transport.

To repeat the local dependency test, use the same
[Chimera revisions and build settings](../chimera-linux/README.md#reproduce)
in disposable checkouts. Save the following as `local.toml` in their
parent directory, pointing at a clean checkout of tag `v0.2.0`.

```toml
[patch."https://github.com/MFSGA/tsubasa-rs.git"]
tsubasa-wire-research = { path = "/path/to/tsubasa-rs" }
```

In each checkout run `cargo --config ../local.toml update -p tsubasa-wire-research`.
Pass the same `--config ../local.toml` before `build` in the
[application commands](../../../../docs/chimera.md). Run
[the matrix](../../../README.md#chimera-endpoints) with
`--separate-target --rounds 3`. This test changes only disposable
lockfiles. The published integration branches still pin `6037231`.

### Loss recovery and migration

We compared [56495aa](https://github.com/MFSGA/tsubasa-rs/tree/56495aa1a041586960b90f6b017f59cc641ad967)
and [15cbcf1](https://github.com/MFSGA/tsubasa-rs/tree/15cbcf15b7eb69bbe36e6c84f6d3d6ec826b74f3).
The latter has the same Rust sources as v0.2.0. Four runs of
`taskset -c 4 ./interop/compare-recovery.sh` per build each matched
1,315,310 repair bytes against Go and verified reconstruction in ten
loss patterns. Each [median](fec/summary.csv) uses 20 timings from the
[raw measurements](fec/samples.csv). The Go column uses the control
paired with the new code.

In the largest case, all 256 packets were missing and each had two parts.
Rust recovery took 4.448 ms, down from 11.468 ms. Go took 8.790 ms.
**Go still encoded this case faster** at 1.672 ms versus 2.124 ms for
Rust. These are isolated coding times.

All four pairings ran three times with and without packet loss.
Each of the [24 four-flow trials](fec/loss.csv) recovered 256 KiB,
including cases dropping large packets 5 and 71 in both directions.
Each of the [24 migration trials](fec/migrate.csv) returned 8 MiB over
16 flows across three sessions. With every 512th large packet dropped
in each direction, median rates were 266.9, 265.8, 324.3 and 358.8
Mbit/s for Go → Go, Rust → Go, Go → Rust and Rust → Rust, respectively.

## Method and reproduction

The host ran NixOS on an AMD Ryzen 7 5800 with Linux 6.18.35, Rust
1.101.0, Go 1.27.5 and Python 3.13.13. CPUs 0–3 ran the driver and a
separate echo process. The client used CPUs 4 and 6, the server 5 and 7.
These logical CPUs represent eight physical cores. Loopback does not
measure Internet latency, independent network paths or other CPUs.

The runner alternated the Rust build order by round and repeated the
unchanged Go control in each group. All Go comparisons above use the
`after` group. Each trial began with a checked Streams exchange or 16
warm-up UDP echoes. Serial latency used 2,048 exchanges per protocol
and round. Each percentile is a median of 32 nearest-rank percentiles.
CSV times are in milliseconds. The bulk phase used four concurrent
8 MiB TCP flows or 16,384 UDP requests of 1,200 bytes at depth 16. The
echo process inverted each byte. The driver checked every response
and sequence number without application retries.

The main comparison covered 768 trials, 8 GiB of bulk TCP replies and
14,155,776 UDP replies, excluding warm-up. The application and coding
tests used separate workloads.

Use the [interop development shell](../../../README.md) and
[pinned Go revision](upstream.rev). Build the Go gateway with
`./interop/build-streams.sh` and commands with `./interop/check.sh`.
At each Rust tag, run
`cargo build --release --locked --features profiles --example gateway`.
Save the resulting executables as `target/gateway-old` and
`target/gateway-new`. Extract each Linux x86-64 archive and put its
two commands in `target/old-bin` or `target/new-bin`.

| Release | Linux x86-64 archive SHA-256 |
|---|---|
| [v0.1.0](https://github.com/MFSGA/tsubasa-rs/releases/download/v0.1.0/tsubasa-rs-linux-x86_64.tar.gz) | `555ef31349c2281c9d00b9bb21234852e72b9f4467021ede2c2d8cd8f1d6100f` |
| [v0.2.0](https://github.com/MFSGA/tsubasa-rs/releases/download/v0.2.0/tsubasa-rs-linux-x86_64.tar.gz) | `358864f10d21779345016519d12c6853f42770853d691d3cfa9771b60bc9bdb8` |

These commands reproduce one series. Use fresh output directories
and CSV names for each repeat. Adapt CPU assignments to the host.
The [observer](observe.py) records scheduling pressure and counts visible
Rust and C build processes after each trial.

```bash
observe=(taskset -c 0-3 python3 -B interop/results/main/v0.2.0/observe.py)
common=(--rounds 8 --latency-samples 2048 --udp-count 16384 --client-cpus 4,6 --server-cpus 5,7)
"${observe[@]}" target/single-pressure.csv -- \
  python3 -B interop/compare_relays.py target/run-single \
  target/old-bin --rust-dir target/new-bin "${common[@]}"
"${observe[@]}" target/dual-pressure.csv -- \
  python3 -B interop/compare_relays.py target/run-dual \
  target/old-bin --rust-dir target/new-bin --cc --fec --paths 2 "${common[@]}"
"${observe[@]}" target/streams-pressure.csv -- \
  python3 -B interop/compare_gateways.py target/run-streams \
  target/gateway-old --rust-gateway target/gateway-new \
  --separate-target --kib 8192 "${common[@]}"
```
