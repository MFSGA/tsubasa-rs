# UDP loopback measurements

This baseline predates short headers. See the [incremental report](wire.md)
for subsequent batches, link probes and the library-level Streams tests.

The [build record](metadata.json) identifies Rust source, the pinned Go
v314.03 release, toolchains, binary digests and the start time in UTC.
The binaries ran sequentially by pairing on one Linux x86-64 host. Each
pair used a fresh random password. Go ran with calibration and firewall
changes disabled. All six cases used the hybrid handshake. Rust used full
packet headers. Go→Go could negotiate additional features including short
headers. Startup and the initial 16 warmup requests were excluded.

## Results

There were 82,944 requests, 82,944 verified upstream deliveries,
82,944 verified echoes within the measurement window and 0
observed duplicates. Each row below summarizes three repetitions of
128 sequential 128-byte pings followed by 1024 1200-byte requests with
16 outstanding. The harness validates the complete request and a reversed
reply. It does not retransmit application messages. The reply timeout
is 500 ms. RTT columns give the medians of the per-round median and
nearest-rank p95. Goodput is the median rate of valid reply payloads,
counted once. The last column compares that rate with Go→Go in the same
case. Values include Python processing and local scheduling. Small
differences can change between runs.

| Mode | Paths | Client → server | Replies | Median ms | p95 ms | Mbps | vs Go→Go |
|---|---:|---|---:|---:|---:|---:|---:|
| Hybrid | 1 | Go → Go | 3456/3456 | 0.0668 | 0.0785 | 424.407 | baseline |
| Hybrid | 1 | Rust → Go | 3456/3456 | 0.064 | 0.0752 | 466.825 | +10.0% |
| Hybrid | 1 | Go → Rust | 3456/3456 | 0.063 | 0.0736 | 456.793 | +7.6% |
| Hybrid | 1 | Rust → Rust | 3456/3456 | 0.06 | 0.0663 | 462.019 | +8.9% |
| CC | 1 | Go → Go | 3456/3456 | 0.0663 | 0.0836 | 411.369 | baseline |
| CC | 1 | Rust → Go | 3456/3456 | 0.0639 | 0.0714 | 461.357 | +12.2% |
| CC | 1 | Go → Rust | 3456/3456 | 0.0699 | 0.0769 | 431.25 | +4.8% |
| CC | 1 | Rust → Rust | 3456/3456 | 0.0607 | 0.0714 | 468.432 | +13.9% |
| FEC | 1 | Go → Go | 3456/3456 | 0.0729 | 0.0923 | 423.891 | baseline |
| FEC | 1 | Rust → Go | 3456/3456 | 0.0696 | 0.1029 | 397.475 | -6.2% |
| FEC | 1 | Go → Rust | 3456/3456 | 0.0718 | 0.0997 | 404.558 | -4.6% |
| FEC | 1 | Rust → Rust | 3456/3456 | 0.0642 | 0.1194 | 449.148 | +6.0% |
| CC + FEC | 1 | Go → Go | 3456/3456 | 0.0735 | 0.0925 | 426.302 | baseline |
| CC + FEC | 1 | Rust → Go | 3456/3456 | 0.0702 | 0.0967 | 403.66 | -5.3% |
| CC + FEC | 1 | Go → Rust | 3456/3456 | 0.0721 | 0.0948 | 424.353 | -0.5% |
| CC + FEC | 1 | Rust → Rust | 3456/3456 | 0.0642 | 0.0974 | 469.059 | +10.0% |
| CC + FEC | 2 | Go → Go | 3456/3456 | 0.0843 | 0.1 | 399.762 | baseline |
| CC + FEC | 2 | Rust → Go | 3456/3456 | 0.0719 | 0.101 | 408.471 | +2.2% |
| CC + FEC | 2 | Go → Rust | 3456/3456 | 0.0765 | 0.1019 | 402.189 | +0.6% |
| CC + FEC | 2 | Rust → Rust | 3456/3456 | 0.0649 | 0.0937 | 471.629 | +18.0% |
| CC + FEC | 4 | Go → Go | 3456/3456 | 0.0824 | 0.0955 | 430.18 | baseline |
| CC + FEC | 4 | Rust → Go | 3456/3456 | 0.0754 | 0.0982 | 422.68 | -1.7% |
| CC + FEC | 4 | Go → Rust | 3456/3456 | 0.0769 | 0.0984 | 393.418 | -8.5% |
| CC + FEC | 4 | Rust → Rust | 3456/3456 | 0.0688 | 0.0958 | 451.139 | +4.9% |

[Per-round counters](rounds.csv) and [summary](summary.csv) cover the
final performance run. [Development measurements](batches.csv) cover
seven earlier pre-commit checks, each with its own Go→Go control. The
scenario names in that file describe Rust options at the time. Go→Go
uses its default hybrid handshake and uses sliding repairs with FEC.
The earlier checks have different flags and should be compared within
their batches.

## Path outage

The relay discarded every packet on path 0 for four seconds during
800-byte traffic at 100 requests/s. The application never retried.
Neither CC nor FEC was enabled. These measurements cover the transition
to the remaining path and recovery on a single host.

| Client → server | Before | During | Final second of outage | After | Requests after recovery on paths 0 / 1 |
|---|---:|---:|---:|---:|---:|
| Go → Go | 300/300 | 351/400 | 100/100 | 600/600 | 274 / 326 |
| Rust → Go | 300/300 | 356/400 | 100/100 | 600/600 | 138 / 462 |
| Go → Rust | 300/300 | 355/400 | 100/100 | 600/600 | 262 / 338 |
| Rust → Rust | 300/300 | 376/400 | 100/100 | 600/600 | 138 / 462 |

[Path counts](paths.csv) include packets of at least 800 bytes by
direction and path before dropping. Total drops include control packets.
The relay verifies distinct source ports and the session ID.

## Adaptive FEC

The [sliding repair test](adaptation.csv) measured eight sparse 800-byte
requests, a burst of 4096 messages and another eight sparse requests.
The relay then dropped one large packet during two more requests and
sent eight further requests. Wire counts below include all client
datagrams of at least 800 bytes. They do not identify individual
encrypted frame types.

| Client → server | Initial wires | Burst echoes | Clean wires | Echoes during loss | Wires after loss |
|---|---:|---:|---:|---:|---:|
| Go → Go | 40 | 4096/4096 | 8 | 2/2 | 24 |
| Rust → Go | 40 | 4096/4096 | 8 | 2/2 | 24 |
| Go → Rust | 39 | 4096/4096 | 8 | 2/2 | 24 |
| Rust → Rust | 40 | 4096/4096 | 8 | 2/2 | 24 |

## Coverage and reproduction

The [controller traces](controller.csv) matched the Go oracle at 113
ACKs for mode, gain and window. The final four traces also compare
bandwidth. The repair sizing oracles matched 7007 generation budgets
and 1008 sliding budgets. The binary matrix passed 27 configurations
with 12 payload sizes, concurrent clients and client restarts. A separate
four-pair run configured 16 paths and passed those delivery checks.
Only the two-path relay test measures individual path usage.

All four pairings passed late server startup, idle continuity and server
restart. In the hybrid test, dropping two greetings and two replies still
produced one session with the phase bit set from the first data packet.
In a separate 8192-byte echo test, all four pairings recovered after the
relay discarded the first two large packets in each direction with FEC.
The separate two-stage KEM retry test applies to the Rust pairings only.
Go→Go negotiates the hybrid handshake by default.

From the repository root, use the pinned checkout in the
[setup instructions](../README.md).

```sh
nix develop .#interop -c ./interop/check.sh
nix develop .#interop -c ./interop/compare-controller.sh
nix develop .#interop -c ./interop/compare-budget.sh
nix develop .#interop -c python3 -B interop/benchmark.py
```

The benchmark writes raw per-ping times, commands, metadata and CSV
files to `target/comparison/`. The functional suite writes
`target/paths.json` and `target/adaptation.json`. The recorded values
are specific to this run. WAN, physical route diversity, calibration
parity, sustained service and production readiness remain unverified.
