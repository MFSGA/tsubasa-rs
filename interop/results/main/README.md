# Tracking Tsubasa main

The [Streams UDP and Chimera comparison](streams-udp/README.md) tests
transport `720ea7e` against Go and the previous Chimera dependency.
It measures upgrading either end separately and both ends together.
The application matrix covers all 16 pairings with Mihomo and Chimera.

The [Chimera CLI matrix](chimera-cli/README.md) tests Client `a2346700`
with the Server integration branch. Both use their checked-in transport
dependency. All 16 pairings with Go, Rust and Mihomo passed three rounds.

The [Streams packet assembly comparison](streams-packets/README.md)
covers the hosted binaries and gateways at `0aab635` alongside v0.2.0
and Go. It includes all four pairings, a separate comparison with
`6ccf5ad` and a 16-pair application matrix with both Chimera programs
linked to the new code.

The [UDP forwarding comparison](udp-forwarding/README.md) covers the
changes after v0.2.0. It includes 16 rounds with the hosted Linux
commands, a separate native UDP driver, the Streams gateways, and
additional checks under varying CPU load.

The [v0.2.0 release comparison](v0.2.0/README.md) uses the two published
Linux archives, the tagged Streams gateways and the pinned Go binaries.
It includes 768 trials with 2,048 latency probes per protocol, host CPU
pressure, loss recovery and the 16-way application matrix.

The [post-v0.1.0 Linux report](linux-performance/README.md) compares
the Streams gateway and the downloadable UDP commands against Go in
192 trials. It includes raw data, CPU placement, archived build hashes
and the two-path p99 latency regression.

The current [Go revision](../../upstream.rev) is
[e06cc89](https://github.com/AFK-in-RL/tsubasa/commit/e06cc89237427763668f77b8517386c28983a465).
The first column is the client. Each run builds the pinned Go commands and
relay fixture and the Rust release binaries on x86-64 Linux. Change the
run name for each measurement.

```sh
nix develop .#interop -c ./interop/batch.sh my-run core
```

Each pair exchanges 12 payload sizes up to 65,507 bytes, including a
concurrent client and restart. Three UDP rounds each check 128 serial
128-byte echoes and 1,024 1,200-byte messages at depth 16. Rates are
median delivered Mbit/s per direction. Latencies are medians of the
three per-round RTT percentiles in milliseconds. Each Streams workload
runs three times, with four flows returning 256 KiB in total or 16
flows returning 8 MiB and moving twice between sessions. The loss cases
drop large packets 5 and 71 in both directions or every 512th large
packet during migration. See [fixtures](../align/README.md) for details.
Loopback scheduling, setup costs and brief bursts affect results.

## Linux Streams batching

We compared [the previous gateway](https://github.com/MFSGA/tsubasa-rs/tree/b2fba7090c1313d24c236da2e510c7886d5b01e6)
with [the new gateway](https://github.com/MFSGA/tsubasa-rs/tree/6037231bf60d500acd0edd702965bd8e25e5a9fc).
On a single Linux path, the sender groups ready datagrams into one
`sendmmsg` call. The new build also measures arrival before decoding,
records departure before sending and matches the Go `reportsQueue`
decision. The Go binary was unchanged. Each cell shows the median
[before](linux-batch/before.csv) → [after](linux-batch/after.csv)
over six rounds. The [full summary](linux-batch/summary.csv) includes
first response, p50 and p99 RTT, CPU and memory.

| Client → server | TCP Mbit/s | TCP p95 ms | UDP Mbit/s | UDP p95 ms |
|---|---:|---:|---:|---:|
| Go → Go | 848.6 → 858.7 | 0.1999 → 0.1858 | 570.1 → 556.2 | 0.1127 → 0.1147 |
| Rust → Go | 548.4 → 782.8 | 0.1644 → 0.2130 | 493.1 → 509.7 | 0.1136 → 0.1192 |
| Go → Rust | 545.9 → 639.0 | 0.1619 → 0.1590 | 534.4 → 538.0 | 0.0973 → 0.1108 |
| Rust → Rust | 390.2 → 706.4 | 0.1363 → 0.1401 | 555.2 → 525.7 | 0.0997 → 0.0958 |

The Rust pair used 160 ms of CPU per process after the initial exchange,
down from 205 ms. Its TCP throughput rose 81.1% while UDP throughput
fell 5.3%. The highest increase in TCP p95 was 0.0486 ms for Rust → Go.
UDP p99 for that pair also rose from 0.1946 to 0.3031 ms.
Even the control varied. These samples measure the combined change and
include host scheduling effects.

The [application workload](../../README.md#compare-two-rust-gateways)
used four simultaneous 4 MiB streams and 1,152 UDP replies per round.
All 48 rounds passed, totaling 768 MiB of TCP bulk responses and 55,296
UDP replies. Processes ran on one Ryzen 7 5800 under NixOS with Rust
1.101.0 and Go 1.27.5. The CPU numbers below describe that machine.
Each client and server had two physical cores available. The test
driver ran on the other four. This setup and the transfer size differ
from the Chimera run.

```sh
taskset -c 0-3 python3 -B interop/compare_gateways.py target/compare-linux target/gateway-before \
  --rounds 6 --kib 4096 --client-cpus 4,6 --server-cpus 5,7
```

Linux socket tests also checked a 64-message burst and a three-message
burst whose second packet exceeded the local UDP limit. The first and
third packets arrived once, in order. Only those two counted toward
emitted wire bytes.

The [hosted run](https://github.com/MFSGA/tsubasa-rs/actions/runs/53036019081)
passed all four Go and Rust pairings, including loss and migration.
Cargo reported 257 passes and two ignored tests. We ran those two
locally with the pinned Go sources. The Go client core completed a
round trip with the Rust responder. The [FEC comparison](../../compare-recovery.sh)
verified reconstruction under ten loss patterns and matched all
1,315,310 bytes of repair data.

## Chimera integration

The [full application matrix](chimera-linux/README.md) covers both directions
with Go, Rust, Mihomo and Chimera. All 48 rounds passed on Linux loopback.
The table lists selected medians for native Streams. See the linked
report for individual rounds, first-exchange timing, build revisions and
separate UDP flow recovery checks.

| Client → server | TCP Mbit/s | TCP p95 ms | UDP Mbit/s | UDP p95 ms |
|---|---:|---:|---:|---:|
| Go → Go | 916.589 | 0.1893 | 516.750 | 0.1302 |
| Rust → Go | 639.346 | 0.1684 | 531.115 | 0.1016 |
| Go → Rust | 670.948 | 0.1713 | 506.549 | 0.0952 |
| Rust → Rust | 664.576 | 0.1365 | 569.554 | 0.0974 |
| Chimera → Go | 604.811 | 0.1808 | 379.583 | 0.1544 |
| Go → Chimera | 608.690 | 0.1747 | 398.194 | 0.1151 |
| Chimera → Chimera | 606.433 | 0.1723 | 351.055 | 0.1287 |

The [initial Chimera run](chimera/README.md) used the same workload
before the Linux sender change. Neither run used CPU affinity.

## First sync after v314.67

[Before](ref314/summary.csv) uses Rust fa67549 with the new Go binaries.
[After](sync314/summary.csv) uses the same binaries and enables earlier
rate trials, paced interactive stripes and recovery via a newly heard
path. The latter also runs `python3 -B interop/bursts.py out.csv 3 rpc`
on overlapping bulk and short writes. Compare individual rounds in each
directory before attributing a difference to a change in the protocol.

The sender chooses usable routes before it offers waiting bytes to the
controller. A paced short write can wait for its next slot without closing
a one-packet FEC group.

```mermaid
flowchart TD
    A[StreamPeer::flush] --> B[Session::flush_stream]
    B --> C[Routes::stream_paths]
    B --> D[Pacer::offer]
    D --> E[Controller::offer]
    B --> F[Connection::poll_on]
    F --> G[Connection::poll_reserved]
    G --> H[Encoder::extend_interactive]
    G --> I[Encoder::expire]
```

All 46 comparison scripts passed against the new reference, including
574 trial states, 512 interactive scheduling samples and 2,048 idle
path sets. Every pairing returned all 3,456 UDP messages. In the
Go-to-Rust direction the three short clean transfers measured 81.962,
67.311 and 74.938 Mbit/s. The median for the longer 16-flow migration
case was 328.190 Mbit/s. These workloads have different startup costs.

## Sustained rate after a burst

The [matrix](sustained/summary.csv) includes all four endpoint pairings.
The [before](sustained/before.csv) and [after](sustained/rate.csv)
experiments each delivered 288 MiB over 36 transfers. Run
`python3 -B interop/lanes.py out.csv 3 clear line fifo` for the same
two-path workload at 8 MB/s and 4 ms per direction. Random loss drops
one large packet in 23 on average. FIFO drops traffic above a 32 KiB
queue. Each cell gives median payload Mbit/s and the median of the
largest read gap per run in ms.

| Client → server | Clear | Random loss | FIFO overflow |
|---|---:|---:|---:|
| Go → Go | 53.382 / 2.178 | 34.151 / 7.477 | 42.951 / 30.391 |
| Rust → Go | 52.847 / 1.995 | 34.835 / 10.609 | 39.898 / 13.981 |
| Go → Rust | 56.826 / 2.373 | 33.050 / 12.576 | 48.437 / 27.383 |
| Rust → Rust | 57.702 / 2.749 | 34.602 / 17.239 | 46.205 / 15.531 |

Rust → Rust with random loss sent 1.578 wire bytes per payload byte
across both directions, down from 1.713. Its FIFO median fell from
49.204 to 46.205 Mbit/s. Go → Go also varied between runs. Three trials
do not establish a speedup. The controller matched 12,288 deterministic
Go observations including the sustained delivery estimate.

## Downlink estimates across sessions

The [four pairings](carried/summary.csv) each completed 3,456 UDP echoes.
Rust → Rust measured 276.183 Mbit/s for UDP and 369.670 Mbit/s for
16 simultaneous Streams during handover. The UDP rate was lower than in
the preceding run. No claim of a throughput gain is made for LINE.

The [two-path trials](carried/rate.csv) used 8 MB/s upstream and 3 MB/s
downstream in the `downlink` case. Three runs per pairing returned a
median 22.070, 21.895, 21.571 and 22.754 Mbit/s respectively in table
order. All six Rust clients in that case received a LINE field. The
median estimate was 3,007,750 B/s from Go and 3,009,000 B/s from Rust.
Go clients do not export the received estimate in this fixture. Symmetric
echo traffic alone did not consistently fill the server path.

Run `python3 -B interop/lanes.py out.csv 3 clear line downlink` and
`./interop/compare-carried.sh` in the interop shell. The latter matched
1,024 Go encodings. Unit tests check IP binding, expiry, confirmation and
version wrap. The throughput trials use fresh clients and do not measure
warm starts.

## Background streams

In addition to the [usual matrix](last/summary.csv),
`TSUBASA_TEST_LAST=1 python3 -B interop/streams.py out.csv` uses one
background transfer and three ordinary transfers. All 24 trials returned
every byte and reached EOF. The Rust receiver checked that exactly one
stream carried the priority flag. Both servers checked the target. Unit
tests also exercise the fallback for peers without CapLast, the 15-packet
budget and preemption by an interactive stream.

| Client → server | Clean Mbit/s | With loss Mbit/s |
|---|---:|---:|
| Go → Go | 244.794 | 129.390 |
| Rust → Go | 307.140 | 191.486 |
| Go → Rust | 260.128 | 192.735 |
| Rust → Rust | 362.453 | 349.700 |

These [samples](last/priority.csv) measure aggregate throughput. They do
not measure per-flow fairness. Rust → Rust UDP returned to 432.280 Mbit/s.
Short Go → Rust transfers in the ordinary matrix still show high variance.

## Public baseline

The [core run](public/summary.csv) also verified the
[background fixture](public/priority.csv) and the Rust library without
default features. All four pairs delivered every UDP payload, including
a concurrent client and a server restart. The 16-stream clean migration
medians were 264.406, 296.013, 343.170 and 354.174 Mbit/s. These are
developer-machine measurements. Hosted CI is a correctness check.

## Optional Tokio client and listener

The [core matrix](tokio/summary.csv) now includes
[async TCP](tokio/tokio.csv) and [async UDP](tokio/tokio-udp.csv).
Each workload uses the same checked payloads and impairment profile as
the explicit socket loop. All 48 async trials passed. The server accepts
the authenticated identity and a fixed symbolic echo target. It has no
outbound network dialer. Median goodput in Mbit/s follows.

| Client → server | TCP | TCP with loss | Inline UDP | Separate UDP |
|---|---:|---:|---:|---:|
| Go → Go | 219.989 | 209.694 | 56.988 | 91.212 |
| Rust → Go | 209.527 | 159.734 | 67.598 | 77.033 |
| Go → Rust | 238.015 | 75.877 | 87.440 | 94.364 |
| Rust → Rust | 223.505 | 206.820 | 139.661 | 93.124 |

A [separate comparison](tokio/first-request.csv) alternated the order of
the two builds for nine rounds per pair. The change sends the first ACK
frequency request while the application is still reading the upload.
The four 64 KiB flows ran over the same Python relay. Go → Rust median
elapsed time fell from 26.464 to 9.205 ms and Rust → Rust from 12.880 to
9.388 ms. Rust → Go rose from 10.168 to 10.437 ms and the unchanged Go
control from 10.458 to 11.423 ms. One subsequent three-trial run on Go
→ Rust reached only 67.935 Mbit/s clean. The first request removes a
source of delay but the short workload remains sensitive to scheduling.

The [adapter tests](../../../tests/transport.rs) include a 9 MiB plus
17-byte transfer across two paths, independent half-close, 272 sequential
opens on one session, wrong credentials, a rejected target and rebinding
the listening port while an application still holds a closed stream.

## Native configuration profiles

Mihomo [b461ca1](profiles/mihomo.rev) accepted the [two example objects](../../../examples/profiles)
in `-t` configuration checks. Against the same source, the generator
accounted for 47 proxy and 27 listener fields declared on the two Go
option structs. The Rust parser and schemas rejected all 35 unsupported
outbound and 20 unsupported listener fields. This check covers parsing.
The [four-pair transport run](profiles/summary.csv) uses Go and Rust.
All pairs returned 3,456 UDP echoes each.

| Client → server | UDP Mbit/s | UDP p95 ms | Tokio TCP Mbit/s | Migration with loss Mbit/s |
|---|---:|---:|---:|---:|
| Go → Go | 390.169 | 0.1101 | 170.113 | 254.639 |
| Rust → Go | 407.709 | 0.0990 | 218.090 | 275.674 |
| Go → Rust | 408.397 | 0.1005 | 196.473 | 349.578 |
| Rust → Rust | 433.477 | 0.0850 | 222.415 | 320.826 |

## End-to-end native Streams

The [application test](../../README.md#native-application-matrix) passed
all 27 process pairs. Each used a fresh credential and process startup.
[Raw samples and medians](gateway/endpoints) include CPU time, peak
resident memory and p50, p95 and p99 latency. Each pair verified 24 MiB
of bulk TCP responses and 3,456 UDP replies over its three rounds.

| Client → server | TCP Mbit/s | TCP p95 ms | UDP Mbit/s | UDP p95 ms |
|---|---:|---:|---:|---:|
| Go → Go | 826.722 | 0.1836 | 519.102 | 0.1191 |
| Go → Rust | 486.836 | 0.1645 | 556.746 | 0.1131 |
| Go → Mihomo | 643.816 | 0.1776 | 507.024 | 0.1193 |
| Rust → Go | 538.284 | 0.1698 | 532.679 | 0.1087 |
| Rust → Rust | 192.504 | 0.1186 | 524.355 | 0.0985 |
| Rust → Mihomo | 520.266 | 0.1609 | 514.681 | 0.1173 |
| Mihomo → Go | 582.488 | 0.2018 | 459.734 | 0.1451 |
| Mihomo → Rust | 401.787 | 0.1689 | 420.608 | 0.1169 |
| Mihomo → Mihomo | 359.81 | 0.1913 | 422.963 | 0.1521 |

The [core suite](gateway/summary.csv) also covers loss, migration and
restarts. Rust → Rust had the lowest median p95 on both transports,
but its bulk TCP rates ranged from 179.736 to 470.485 Mbit/s. The
Go → Go median was 826.722 Mbit/s. Each Rust fixture runs one Tokio
I/O thread. Go and Mihomo have the normal Go runtime scheduler.
