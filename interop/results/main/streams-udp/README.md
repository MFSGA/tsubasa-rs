# Streams UDP and the two Chimera builds

[Transport 720ea7e](https://github.com/MFSGA/tsubasa-rs/commit/720ea7e055bdac9accbdda7e7e3bf5fcde8d1162)
writes a single unfragmented Streams datagram directly into its outgoing
packet when it needs no repair symbols. Fragmentation and FEC retain their
existing paths. This changes neither the public API nor the wire format.
The [hosted interoperability run](https://github.com/MFSGA/tsubasa-rs/actions/runs/53061207617)
and [four native builds](https://github.com/MFSGA/tsubasa-rs/actions/runs/53061219995)
passed. The downloadable v0.2.0 relay uses a different revision.

## Upgrading one or both ends

The [pinned Client](https://github.com/MFSGA/Chimera_Client/tree/a2346700a9b37d4ac3b83145cadc2d7a787813dc)
and [pinned Server](https://github.com/MFSGA/Chimera_Server/tree/46d0d812fb378ea5256e8cc95370fd055914036e)
use [6037231](https://github.com/MFSGA/tsubasa-rs/tree/6037231bf60d500acd0edd702965bd8e25e5a9fc).
The [candidate Client](https://github.com/MFSGA/Chimera_Client/tree/9e2e3c7b6e28d48e997b0008cc454e8b453f14cb)
and [candidate Server](https://github.com/MFSGA/Chimera_Server/tree/907400fc0925283cf53c0cacce8f996e445cda6e)
use 720ea7e. Both builds used their checked-in locks and the same application
code. The numbers reflect the complete dependency upgrade. It also adds
batching and a different AEAD backend on this host.

[Go e06cc89](https://github.com/AFK-in-RL/tsubasa/tree/e06cc89237427763668f77b8517386c28983a465)
and Rust 720ea7e are fixed-target Streams gateways. Chimera and
[Mihomo b461ca1](https://github.com/MetaCubeX/mihomo/tree/b461ca187cddd6420d7a36da48a974db03155c73)
use SOCKS5 and routing. Compare the gateways with each other and the
full applications with each other. Each cell is the median of eight rounds.
Throughput counts verified payload in one direction over a round trip.
Latency is round-trip time in microseconds.

| Client → server | TCP Mbit/s | UDP Mbit/s | TCP p95 | UDP p95 | TCP p99 | UDP p99 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Go → Go | 1,007.1 | 649.6 | 187.8 | 111.0 | 227.3 | 136.0 |
| Go → Rust | 1,437.9 | 696.4 | 159.8 | 97.2 | 192.2 | 118.0 |
| Rust → Go | 1,364.1 | 648.0 | 171.8 | 112.8 | 235.2 | 141.3 |
| Rust → Rust | 1,569.5 | 712.3 | 152.3 | 98.2 | 183.2 | 123.8 |
| Mihomo → Mihomo | 477.1 | 412.9 | 192.6 | 177.7 | 226.6 | 217.2 |
| pinned → pinned | 739.2 | 454.3 | 156.1 | 121.2 | 192.8 | 145.4 |
| pinned → candidate | 808.5 | 451.9 | 154.2 | 121.6 | 183.4 | 152.0 |
| candidate → pinned | 629.2 | 445.7 | 160.1 | 117.7 | 193.2 | 142.4 |
| candidate → candidate | 1,915.9 | 476.7 | 161.4 | 115.9 | 188.6 | 137.2 |

Rust led Go in TCP and UDP throughput in all eight rounds. Median rates
rose 55.8% and 9.7%, respectively. TCP p99 fell 19.4% and UDP p99 fell
9.0%. Median process CPU time for the combined workload was 430 ms on
each Rust endpoint, compared with 610 ms and 690 ms for Go.

For Chimera, upgrade the server first if the two deployments must be
separate. In this run, upgrading only the client reduced TCP throughput
by 14.9%. Upgrading only the server raised it by 9.4%. With both upgraded,
TCP throughput rose 159.2% and UDP rose 4.9% over the old pair. TCP p95
increased 3.4%. TCP and UDP p99 fell 2.2% and 5.6%. The new pair exceeded
Mihomo by 301.6% on TCP and 15.5% on UDP. Its UDP rate remained 26.6%
below the simpler Go gateway pair. Both Chimera adapters still submit
one UDP message at a time. The Rust gateway can submit a batch.

The first request includes connection setup and, for the applications,
SOCKS5 negotiation. Its median took 107.8 ms for the old Chimera pair and
109.4 ms for the new pair. The table measures established sessions.

## Coverage and reproduction

The [72 paired trials](trials.csv) verified 2.25 GiB over TCP and
1,327,104 UDP replies. Each used four concurrent 8 MiB TCP streams and
16,384 UDP datagrams of 1,200 bytes at depth 16. Each p95 and p99 came
from 2,048 serial 128-byte requests per protocol, after a checked first
exchange. The order reversed each round and rotated every two rounds.
CPU pressure measures the share of each trial during which runnable tasks
on the host waited for CPU time. It includes the benchmark itself and
ranged from 0.39% to 11.73%. This shared Ryzen 7 5800 host used NixOS x86-64 and
one IPv4 loopback path. Tail latency varies with load. Internet paths,
other CPUs and the stand-alone relay need separate measurements.

The [application matrix](matrix.csv) ran all 16 pairings three times,
including both candidate applications. All 48 passed, with 384 MiB of TCP
payload and 55,296 checked UDP replies. This shorter run overlapped with
compilation, so its rates are excluded from the comparison. In each of the
[four recovery checks](oversize.csv), a Go client received two short
replies on the same socket after the server dropped a 4 KiB reply. Both example
profiles passed in isolated IPv4 and IPv6 networks. TCP and UDP reached
port 9000 before and after a denial. Neither reached port 9001.

Two earlier matrix attempts ended at the first TCP exchange with Mihomo
as server, once with Go and once with Rust. The listener could bind before
forwarding began. The [updated runner](https://github.com/MFSGA/tsubasa-rs/commit/610137aa1317c7c274ab32417e25f7c8e5c4f106)
waits for the post-up hook and the socket. It never retries that exchange.

Build the [gateways and Mihomo](../../../README.md#native-application-matrix),
then the [two pairs of applications](../../../../docs/chimera.md) with
[the same release settings](../chimera-linux/README.md#reproduce).
Set the four variables to the corresponding binary paths. Select available
CPUs on your host and use a fresh CSV path.

```sh
taskset -c 0-3 python3 -B interop/results/main/streams-udp/compare.py target/paired.csv \
  --pinned-client "$OLD_CLIENT" --pinned-server "$OLD_SERVER" \
  --candidate-client "$NEW_CLIENT" --candidate-server "$NEW_SERVER" \
  --client-cpus 4,6 --server-cpus 5,7 --separate-target \
  --latency-samples 2048 --udp-count 16384 --kib 8192 --rounds 8
python3 -B interop/results/main/streams-udp/summarize.py target/paired.csv
```
