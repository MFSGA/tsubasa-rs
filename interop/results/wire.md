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
