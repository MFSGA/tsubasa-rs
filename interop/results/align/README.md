# Incremental transport comparison against Go v314.03

Each directory contains [an example summary](baseline/summary.csv), three
UDP rounds per pairing and the two sets of 24 Streams trials. The first
name is the client. The baseline is Rust 366f66c. All Go builds come from
9d262116bb47a0c2b657286ba4baf90e4cadc79c. Tests run sequentially on a
single x86-64 Linux host using IPv4 loopback. No change to the Go checkout
or to the published relay implementations is required.

Run the following from the Rust repository in the interop shell.

```sh
./interop/compare-stripes.sh
./interop/batch.sh my-run
cat target/align/my-run/summary.csv
```

Each pairing checks the hybrid two-path UDP commands with CC and FEC,
12 message sizes up to 65,507 bytes, two independent application clients
and a restart. Speed tests disable periodic calibration. There are three
rounds of 128 small requests and 1024 large ones, with a deadline of 500 ms
and no application retries. Failure to return a message once is an error.
The [Streams fixture](../../README.md#multiplexed-streams) runs four flows,
checking each byte over hybrid sessions. The two loss events in **each**
direction discard packets 5 and 71 of at least 800 bytes. The inline and
separate columns are UDP flows over Streams with no induced loss.

All rates are medians of three runs in returned payload Mbit/s. Ping p50 and
p95 columns are medians of per-run values in ms. The proxy, echo services
and scheduling contribute to short-run variation. Measurements are useful for
finding stalls and regressions. They do not characterize a physical link.

## Batches

- [Baseline](baseline/summary.csv) measured before the following changes.
- [Adaptive stripes](stripes/summary.csv) matched 11 Go group limits, 128
  sequential loss estimates and 576 repair decisions. The Rust recovery
  test erased 65 of 256 members for both symbol layouts. The Go → Rust
  stream median fell from 218.681 to 92.447 Mbit/s. Without constant
  parity packets the fixed 32-packet flight spends more time waiting for
  reports. Asking for a shorter ACK delay closed only part of that gap.
- [Streams scheduling](scheduler/summary.csv) uses a byte budget,
  transmission clock and coalesced feedback. Run `./interop/compare-schedule.sh`
  to check 120 acknowledgement intervals, 28 timeout values and 64 pacing
  deadlines. Go → Rust improved from 92.447 to 152.409 Mbit/s in the clean
  trial. The baseline was 218.681. Rust → Rust rose from 151.310 to 250.526.
