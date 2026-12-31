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
