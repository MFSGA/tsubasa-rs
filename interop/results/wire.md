# Wire v2 incremental interoperability

[Per-batch measurements](wire.csv) use the unmodified v314.03 Go commands
at 9d262116bb47a0c2b657286ba4baf90e4cadc79c. The pair order is client → server.
For each pair, measure.py checks a reversed echo from an independent UDP
socket. Totals include three repetitions of 128 sequential 128-byte requests
and 1024 1200-byte requests with 16 in flight. Samples time out at 500 ms.
RTT median and p95 are medians of the three sequential runs' respective
statistics. Goodput is the median returned application Mbit/s for the
windowed runs. The 16 warmup requests are excluded. No application retries.

Each batch also runs the 12 payload sizes (1 to 65,507 bytes), two clients
and restart with all four pairings. Reproduce after building the binaries
with check.sh, inside the interop shell.

```sh
mkdir -p target/results
python3 -B interop/measure.py --handshake hybrid --cc --fec --paths 2 --output target/results/sample.json
PYTHONPATH=interop python3 -B -c 'import measure,matrix
for c,s in measure.PAIRS:
    matrix.run(c,s,cc=True,hybrid=True,fec=True,paths=2)'
```

- **bind** passed on a non-loopback IPv4 address of the same machine
  (set TSUBASA_TEST_HOST to a local address before both commands). This tests
  non-loopback routing and binding on the host. No WAN or physical link was traversed.
- **compact** passed the loopback matrix above. All four pairs also passed with generation FEC, a forced single loss in each direction, and hybrid handshake erasures of two pieces per direction.
- **thirds** passed the matrix and `python3 -B interop/link_checks.py`. The relay cut the old session after 960-byte traffic. The first new greeting measured 496, 501, 540 and 511 bytes in CSV pair order. With all long greetings dropped the clients retried at 246, 246, 222 and 279 bytes and received echoes. Sizes vary with padding. The initial Go→Rust trial stayed at 263 bytes because requested periodic reports were missing. Handling the reports-wanted declaration fixed that case.
- **mtu** passed the matrix. With `python3 -B interop/link_checks.py mtu`, the local relay discarded downstream UDP payloads above 1273 bytes. All four pairs reached 1273 and delivered ten distinct 4132-byte replies. Seconds to the tenth echo from launch were 3.093, 2.785, 2.789, 2.786 in CSV order. Counts discarded including probes were 52, 55, 22, 31. This trial used concurrent local pairs. Without sender-side probing the first Go→Rust trial timed out.
- **schedule** passed the matrix, 113 rate samples, four queue-trend decisions and 8015 repair budgets. In [split-address tests](split.json) each path had its own source IP (`interop/paths.py --split-ip`). Blocking path 0 for four seconds yielded 358, 366, 364 and 388 echoes per 400 requests. Every pair delivered the last 100 requests during the outage and all 600 after it, with both paths in use again. The first Rust→Go trial left the recovered path idle. Pausing MTU probes on silent paths kept the retry schedule independent.
- **streams** passed the UDP matrix and 24 [Streams runs](streams.csv) with the [library fixture](../README.md#multiplexed-streams). Median returned Mbit/s were 253.065, 146.112, 193.001, 108.358 on a clean relay and 153.773, 36.744, 212.585, 37.318 with two erasures in each direction. The first Rust→Go prototype took 6.7 seconds without path reports on stream acknowledgements. Sending both reports together removed this stall.
- **flow** passed the UDP matrix, [24 reliable stream runs](streams-flow.csv)
  and [24 UDP flow runs](datagrams.csv). Each receiver checked every byte.
  A gap report can trigger an early retransmission. The sender no longer
  retains repair packets for retransmission. A PING advances the receiver
  past a missing best-effort packet when it blocks a reliable acknowledgement.

## Final measurements

The seven batches above each returned 3456 of 3456 UDP messages per pair
with zero observed duplicates. The total of 96,768 excludes warmups, the
size matrix, the Streams fixtures and intentional path failures. All
ordinary UDP speed runs use two paths, hybrid, CC and FEC with periodic
calibration switched off on both clients. The link tests measure calibration
separately.

| Client → server | RTT p50 ms | p95 ms | UDP Mbit/s | Stream Mbit/s | Stream with drops | Inline UDP | Separate UDP |
|---|---:|---:|---:|---:|---:|---:|---:|
| Go → Go | 0.0827 | 0.0979 | 398.945 | 173.519 | 234.450 | 60.907 | 86.005 |
| Rust → Go | 0.0720 | 0.0998 | 411.848 | 130.623 | 124.349 | 59.946 | 107.745 |
| Go → Rust | 0.0775 | 0.1055 | 394.686 | 207.085 | 210.875 | 90.864 | 128.818 |
| Rust → Rust | 0.0662 | 0.0970 | 374.853 | 137.446 | 137.024 | 81.084 | 147.687 |

All throughput columns give medians in returned application Mbit/s. The
last four use single-path hybrid sessions via the library APIs. Each
byte-stream trial opens four streams of 64 KiB. The drop case discards
two large packets in each direction. Each UDP flow trial returns 64
messages of 512 bytes across four flows. See the [fixture details](../README.md#multiplexed-streams)
for the different echo services, timers and Go configuration.

The table uses consecutive runs after the other tests finished. The
[earlier stream run](streams-flow-overlap.csv) and [earlier UDP flow run](datagrams-overlap.csv)
overlapped the general regression suite. Results vary on short transfers.
Even in the isolated run, Go → Go with drops ranged from 89.104 to 243.204
Mbit/s. A higher sample with drops is insufficient evidence of any gain
from loss. None of these results measure sustained throughput across hosts.
