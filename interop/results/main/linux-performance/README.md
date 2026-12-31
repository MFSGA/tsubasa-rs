# Linux loopback performance after v0.1.0

[Rust 56495aa](https://github.com/MFSGA/tsubasa-rs/tree/56495aa1a041586960b90f6b017f59cc641ad967)
delivered **1,805.6 Mbit/s over TCP** through the Streams gateway, up
from 690.9 in [v0.1.0](https://github.com/MFSGA/tsubasa-rs/releases/tag/v0.1.0).
[Go e06cc89](https://github.com/AFK-in-RL/tsubasa/tree/e06cc89237427763668f77b8517386c28983a465)
delivered 989.3 Mbit/s in the same run. The two Rust endpoints beat two Go
endpoints on TCP throughput in all eight rounds and on UDP throughput
in seven of eight rounds in each workload.

This measures one x86-64 machine on loopback. It cannot predict Internet
performance or performance on other CPUs. The optimized build is newer
than the public v0.1.0 archive. The four native archive jobs and the
[four-way interoperability tests](https://github.com/MFSGA/tsubasa-rs/actions/runs/53045319898)
passed for the [same commit](https://github.com/MFSGA/tsubasa-rs/actions/runs/53045327687).

## Streams gateway

The TCP and UDP tests use the Rust library through its
[gateway example](../../../../examples/gateway.rs) and the
[Go relay library](../../../gateway_oracle.go). Here and below,
throughput is delivered application Mbit/s per direction. The timer
covers sending and receiving all replies. Each byte counts once.
Latency is round-trip time in microseconds. The CSV files use milliseconds.

| Client → server | TCP Mbit/s | TCP p95 µs | TCP p99 µs | UDP Mbit/s | UDP p95 µs | UDP p99 µs |
|---|---:|---:|---:|---:|---:|---:|
| Go → Go | 989.3 | 173.3 | 207.2 | 686.2 | 105.3 | 139.3 |
| Rust → Go | 1,580.7 | 149.8 | 179.1 | 724.2 | 100.3 | 145.8 |
| Go → Rust | 1,491.8 | 146.7 | 182.3 | 707.0 | 96.3 | 115.0 |
| Rust → Rust | 1,805.6 | 119.6 | 148.9 | 811.1 | 86.9 | 102.9 |

With both ends in Rust, TCP throughput was 82.5% higher and UDP throughput
was 18.2% higher than with both ends in Go. TCP p95 fell by 31.0% and
UDP p95 by 17.5%. Median client and server CPU time after the initial
exchange was 260 and 265 ms for Rust, 360 and 425 ms for Go.
The Rust client talking to the Go server had a slightly higher UDP p99
than the Go pair. Rust-to-Rust UDP ranged from 555.9 to 826.5 Mbit/s.

See the [before samples](streams/before.csv), [after samples](streams/after.csv)
and [summary](streams/summary.csv) for first response, p50, p95, p99,
process CPU and peak resident memory.

## Standalone UDP commands

These are fixed-destination UDP relays. The standalone archives do not
contain the TCP gateway. Both workloads use a hybrid handshake and
disable client calibration. The second workload enables congestion
control and FEC and asks for two paths to the same loopback address.

| Client → server | One path Mbit/s | p95 µs | p99 µs | Two paths, CC + FEC Mbit/s | p95 µs | p99 µs |
|---|---:|---:|---:|---:|---:|---:|
| Go → Go | 501.6 | 102.1 | 123.1 | 592.2 | 100.1 | 111.3 |
| Rust → Go | 594.5 | 82.2 | 90.7 | 585.5 | 98.7 | 120.7 |
| Go → Rust | 602.4 | 83.0 | 92.0 | 586.4 | 101.2 | 120.0 |
| Rust → Rust | 733.3 | 79.4 | 96.0 | 656.6 | 96.5 | 120.3 |

Rust-to-Rust throughput rose 46.2% over Go on one path and 10.9% with
two paths. Median p95 fell by 22.2% and 3.6%, respectively. **Two-path
p99 was 8.1% higher for Rust.** In round seven Rust p99 reached 3.2863 ms.
Both mixed pairs were slightly below Go-to-Go throughput with two paths.
One-path Rust p99 rose from 86.6 to 96.0 µs relative to the old binary.

| Workload | v0.1.0 samples | 56495aa samples | Medians |
|---|---|---|---|
| One path | [Before](single/before.csv) | [After](single/after.csv) | [Summary](single/summary.csv) |
| Two paths | [Before](dual/before.csv) | [After](dual/after.csv) | [Summary](dual/summary.csv) |

## Recovery and session changes

An earlier [Streams checkpoint](https://github.com/MFSGA/tsubasa-rs/tree/b62dc080791880a79afc5a36598926d5044ca6af)
shares immutable source bytes between the repair encoder and retransmission
history. Each of the four pairings ran three times with and without losses.
All 24 [four-stream trials](fec-loss.csv) returned the full 256 KiB, including
runs dropping large packets 5 and 71 in each direction. All 24
[migration trials](fec-migrate.csv) returned 8 MiB over 16 flows using three
successive sessions. With every 512th large packet dropped in each direction,
median migration throughput was 262.3 Mbit/s for Go → Go, 262.1 for Rust → Go,
290.7 for Go → Rust and 349.1 for Rust → Rust.

## Method and reproduction

The host ran NixOS with Linux 6.18.35, an AMD Ryzen 7 5800, Rust 1.101.0,
Go 1.27.5 and Python 3.13.13. CPUs 0–3 ran the driver and the separate
echo process. CPUs 4 and 6 ran the client, 5 and 7 the server. These eight
logical CPUs are on distinct physical cores. Other host tasks could run.
The test uses fresh processes for each sample, one unchanged Go build and
alternating Rust build order. Each table shows the medians in the
`after` group. The `before` group repeats the unchanged Go control.
For instance, its TCP median was 1,089.6 Mbit/s. Compare within a workload
and account for this variation.

Each workload has eight rounds × four pairs × two builds. All 192 trials
passed byte validation. The echo process inverted each byte. The driver
checked the returned bytes and UDP sequence numbers without application
retries. Each endpoint first exchanged a test request for Streams or 16
warm-up packets for the commands. Every serial latency sample used 128
bytes. Each percentile is the median of eight per-round nearest-rank
percentiles over 128 requests. The p99 is sensitive to a few slow samples.

The bulk phase used four concurrent 8 MiB TCP flows and 16,384 UDP
messages of 1,200 bytes with at most 16 outstanding. This gives 2 GiB of
bulk TCP replies across the Streams trials and 3,170,304 checked UDP
replies across the three workloads, excluding warm-up.

Use the [pinned checkout](upstream.rev) and the
[interop shell](../../../README.md). Build `target/go-gateway` with
`./interop/build-streams.sh` and the Go commands with
`./interop/check.sh`. Build each Rust gateway at the indicated revision
using `cargo build --release --locked --features profiles --example gateway`.
Save the two executables as `target/gateway-old` and `target/gateway-new`.

For the UDP commands, extract the Linux x86-64 archive from each build.
Place the client and server in `target/old-bin` and `target/new-bin`.
The tested GitHub archives have these SHA-256 digests. The Actions
artifact expires, so a rebuild may be needed. Use
[the native package build](../../../../docs/releases.md#check-a-linux-archive-locally)
at the same commit and check `REVISION.txt`. Archive timestamps and
compiler paths can change the digest on a rebuild.

| Build | Linux x86-64 archive SHA-256 |
|---|---|
| v0.1.0 | `555ef31349c2281c9d00b9bb21234852e72b9f4467021ede2c2d8cd8f1d6100f` |
| 56495aa | `19e5d13bd841eec8ab77c6c21f307446d51a4ddeb0b4ad8ae17c847ad1f0b8c3` |

Use fresh output directories and adapt the CPU lists to the host.

```bash
common=(--rounds 8 --udp-count 16384 --client-cpus 4,6 --server-cpus 5,7)
taskset -c 0-3 python3 -B interop/compare_gateways.py target/run-streams \
  target/gateway-old --rust-gateway target/gateway-new \
  --separate-target --kib 8192 "${common[@]}"
taskset -c 0-3 python3 -B interop/compare_relays.py target/run-dual \
  target/old-bin --rust-dir target/new-bin --cc --fec --paths 2 "${common[@]}"
taskset -c 0-3 python3 -B interop/compare_relays.py target/run-single \
  target/old-bin --rust-dir target/new-bin "${common[@]}"
```
