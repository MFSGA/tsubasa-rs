# UDP forwarding under load

Measure an existing Chimera Server and a candidate under the same Tsubasa Streams
load. The comparison includes the four independent Go/Rust pairs. It runs locally
on Linux, binds IPv4 loopback addresses and generates a fresh credential per trial.
The Go reference is fixed by [upstream.rev](../upstream.rev).

Build both Chimera versions in their respective checkouts. Keep the resulting
executables at separate paths. Use the same release profile and features for both.

```sh
nix develop -c cargo build --locked --release -p chimera_server_app \
  --no-default-features --features tsubasa,freedom-protection,traffic
```

From the root of this repository, set `OLD_SERVER` and `NEW_SERVER` to those
paths. The build reads a local Go checkout at `../tsubasa` or `TSUBASA_REF`.
Choose disjoint CPU lists available to your process or omit all CPU flags to
let Linux place the processes. The load clients use the default Go and
Tokio worker counts. Leave `GOMAXPROCS` and `TOKIO_WORKER_THREADS` unset
for comparisons based on CPU affinity. Always use a fresh output filename.

```sh
nix develop .#interop -c bash interop/udp-forward/build.sh
python3 -B interop/udp-forward/test_compare.py
python3 -B interop/udp-forward/compare.py target/udp.csv \
  --baseline "$OLD_SERVER" --candidate "$NEW_SERVER" --socket-stats \
  --echo-cpus 0,1 --client-cpus 4,6 --server-cpus 5,7
python3 -B interop/udp-forward/summarize.py target/udp.csv
```

The default cases are `large`, `small` and `paced`. Pass `--case` once per
desired case to both Python commands to select a different set. The default
eight rounds balance position and immediate predecessor across all eight
client/server pairs. Keep `--rounds` identical in both commands. Use
`--count 524288` in the measurement command for eight times as many echoes
per trial. A trial times out if the load takes more than 45 seconds.

Pass `--socket-stats` to read per-process UDP drops on Linux after timing.
The runner matches socket inodes from each child's open descriptors against
its UDP tables in `/proc`. Raw rows show the live socket count and lifetime
drops, including warmup. The summary sums drops over all trials in the group.
Closed sockets are absent. These counters cover receive queues only and
cannot detect every form of packet loss. Omit the flag if access to these
tables is restricted. Empty fields mean the counters were not collected.

Pass `--chimera-stats` to the measurement command to enable per-user,
inbound and outbound traffic counters on both Chimera servers. The
`chimera_stats` column identifies the matrix-wide setting. The independent
Go/Rust controls use the same configuration in both modes.

To check scheduling under contention, limit the server to one available
CPU. Include both a saturated run and a fixed rate with the same 1,024
flows. Record the P50 as well as the tail and throughput. Use a separate
output file for a multi-core control.

```sh
python3 -B interop/udp-forward/compare.py target/one-core.csv \
  --baseline "$OLD_SERVER" --candidate "$NEW_SERVER" \
  --server-cpus 5 --client-cpus 4,6 --echo-cpus 0,1 \
  --socket-stats --chimera-stats --case many --case peak --case paced-peak
python3 -B interop/udp-forward/summarize.py target/one-core.csv \
  --case many --case peak --case paced-peak
```

| Case | Sessions | Flows | Payload in bytes | Sending pattern |
| --- | ---: | ---: | ---: | --- |
| large | 8 | 64 | 1200 | Closed loop |
| small | 8 | 128 | 128 | Closed loop |
| paced | 8 | 128 | 128 | One request per flow every 1.3 ms |
| tiny | 8 | 128 | 64 | Closed loop |
| many | 32 | 512 | 128 | Closed loop |
| packed | 4 | 512 | 128 | Closed loop |
| peak | 64 | 1024 | 128 | Closed loop |
| paced-peak | 64 | 1024 | 128 | One request per flow every 20.48 ms |
| varied | 8 | 128 | 64, 128, 512, 1200 | Closed loop |
| equal-burst | 4 | 8 | 1200 | 16 requests at a time per flow |
| alternating | 4 | 8 | 1200, 128 | 16 requests at a time per flow |
| short-tail | 4 | 8 | 1200, 1200, 1200, 128 | 16 requests at a time per flow |

The two peak cases keep 1024 flows open. Allow enough file
descriptors for one socket per flow plus the listener and runtime.
With `varied` the flows start at staggered positions and cycle through all four
sizes, averaging 476 bytes per echo.

The last three cases exercise batches on the same flow. Each uses one
batch submission per 16 datagrams. Each RTT starts just before that
submission and ends when the client reads the individual reply. Replies
may arrive out of order within the batch. The client checks all 16
sequences exactly once before starting its next batch. The `alternating`
and `short-tail` cases average 664 and 932 bytes respectively. Compare
them with `equal-burst` to study the cost of changes in packet size.

Each client uses the native Streams API. By default the load generators
open up to 128 flows at once during warmup, so the 512-flow case measures established
traffic even with a small accept queue. Set `--open-burst 512` on the
measurement command to stress simultaneous admission as well. All flows
stay open together throughout measurement. The raw CSV includes the
warmup group limit, the timeout and the time from starting the client to
readiness. To isolate startup problems, compare `--case many` and
`--case packed` with `--open-burst 512 --warmup-timeout 2` on the
measurement command. This gives each client two seconds to establish
its sessions and verify the first reply on every flow. Preserve failures
and report the number of successful rounds for each pair separately.

After a verified warmup on every flow, the controller starts process
accounting and releases the load. By default each trial measures 65,536
echoes. Outside the burst cases each flow awaits one reply at a time. The
target enforces a unique, stable source per flow. Clients check the flow ID,
sequence and every byte of the inverted reply. Both paced cases measure from the scheduled
send time, including backlog and wakeup delay. All flows share each deadline.
The offered rates are 100.82 Mbps for `paced` and 51.2 Mbps for `paced-peak`.
The latter releases 1024 requests together, so it exposes queueing under
bursts at a fixed offered load. A client can fall behind schedule.

The summary reports trial medians and lists warmup time separately.
Mbps counts the application payload once per echo. Latency percentiles
use nearest ranks. The `tail_mean_us` column averages the slowest
1% of echoes within each trial, rounding the sample
count up. Like the percentiles, its summary is the median across trials.
The summary uses the server process CPU clock between the two barriers.
The raw table also keeps the coarser user and system accounting from /proc.
One fully occupied CPU is 100%. The client and server RSS columns show the median of samples taken before teardown.
Compare CPU per echo and completion rate together. Go and standalone Rust
are protocol controls. Chimera also checks routing and outbound policy.
Client scheduling affects both latency and rate, so compare server versions
with the same client. Loopback cannot predict WAN results.

If a trial fails, its row contains an error and the runner continues with
the other pairs before returning failure. The summary rejects incomplete,
duplicate or failed matrices. Retain these raw measurements and diagnose
the cause before running a new comparison.
