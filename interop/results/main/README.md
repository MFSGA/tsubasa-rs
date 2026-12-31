# Tracking Tsubasa main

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
