# Incremental transport comparison against Go v314.03

Each directory contains [an example summary](baseline/summary.csv), three
UDP rounds per pairing and the two sets of 24 Streams trials. The first
name is the client. The baseline is Rust 366f66c. All Go builds come from
9d262116bb47a0c2b657286ba4baf90e4cadc79c. Within each matrix throughput tests run
sequentially on a single x86-64 Linux host using IPv4 loopback.
Some development matrices overlapped separate diagnostic experiments.
Low-rate discovery runs the four pairings concurrently on separate
sockets for each scenario. No change to the Go checkout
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

The size trigger, send classification and initial repair budget batches
use the common four-pair UDP, Streams, datagram and migration checks,
followed by their own focused tests. The returning-path batch reruns
the full suite. Each summary lists only the workloads actually run.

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
- [Session migration](migration/summary.csv) exercised 48 moves in
  [24 transfers](migration/migration.csv). All 192 MiB were returned
  correctly despite 315 deliberate losses. Median rates during clean moves
  were 293.309, 237.651, 318.775 and 307.095 Mbit/s in table order.
  The largest gap between large reply packets on successive sessions was
  3.301 ms.
- [Rate recovery](congestion/summary.csv) tests the previous path's best
  delivery estimate after a replacement. The reference scripts
  `./interop/compare-controller.sh` and `./interop/compare-resume.sh`
  matched 113 ACK samples, four queue trends and 560 states from 140
  rate recovery cases. The ordinary batch verified 24 migrations with
  320 drops across the impaired runs. Rust → Rust short clean throughput
  decreased from 246.985 to 174.952 Mbit/s while migration throughput
  moved from 307.095 to 305.469. A [separate repeat](congestion/short-repeat.csv)
  of 12 clean short runs per pair gave medians of 226.800, 241.845,
  132.977 and 243.036 Mbit/s. Go → Rust showed the largest spread, from
  65.630 to 248.389 Mbit/s. The original three runs remain in the batch
  and the repeat does not replace them.

- [Path selection](routes/summary.csv) matched 2,048 Go active sets
  and steady path choices for direct paths. Under [opposite one-way
  delays](routes/directions.csv), each pairing returned all 800 requests
  and used the fast leg for the final 100 large packets per direction in
  each stage. [Before this change](routes/directions-before.csv), the Rust
  ends split those packets about evenly. During a [four-second
  interruption](routes/failover.csv), echoes out of 400 were 353, 363,
  361 and 385. All pairs delivered the final 100 requests during the
  outage and 600/600 after recovery. The simulated paths share a host.
  For details see [the relay procedure](../../README.md#directional-path-delays).
- [Multipath Streams](lanes/summary.csv) passed the [36 trial
  batch](lanes/lanes.csv) after fixing a stall in an earlier Rust → Go
  interruption. A ping advanced the retention watermark past the start
  of an incomplete stripe. The receiver had discarded the prefix needed
  to solve for the missing members. A regression test keeps this prefix
  even when earlier non-member packets are lost. Expanded reports can
  also name up to 400 stripes every eighth of a trip. The fixed-clock
  reference check matched 9,532 results. The clean 8 MiB trials returned
  269.833, 217.281, 276.474 and 342.307 Mbit/s. The three-run medians
  under permanent interruption fell to 118.247, 209.626, 81.949 and
  277.962 Mbit/s. A [30-run repeat per pair](lanes/stress.csv) delivered
  960 MiB with 45,535 deliberate drops. Medians were 270.111, 204.326,
  247.420 and 257.005 Mbit/s. The p95 gaps to the first surviving large
  reply were 9.297, 8.168, 0.562 and 13.556 ms (nearest rank). Small
  samples vary markedly with the timing of the interruption.
- [Receiver calibration](calibration/summary.csv) matched Go's 60
  surveys and 45,090 sizing plans. The [configured profile](calibration/profiles.csv)
  returned all 2,680 payloads and the relay dropped no packets.
  A previously unanswered CARRY declaration had added seven bytes to
  Go → Rust datagrams. After acknowledging it, each pair sent 145
  packets at 537 bytes in each direction without FEC and 147 with FEC.
  The [downstream MTU trial](calibration/mtu.csv) reached 1273 bytes for
  all pairs, returning ten distinct replies in 3.104, 2.797, 2.780 and
  2.785 seconds. The single-path sender now continues sending short
  probes even when its long requests receive no reply.
  In the skew trial Go → Rust delivered 70.755 Mbit/s. In a
  [ten-run repeat](calibration/skew-repeat.csv), medians were 259.997,
  157.171, 155.180 and 229.427. In ten Rust → Rust trials, every upload
  went predominantly by the lower-delay path, but no download did.
  This is a remaining difference from Go → Go (10/10 in each direction).
- [Tunnel feedback](feedback/summary.csv) matched 512 additional Go
  in-flight byte counts and earliest unconfirmed send times. In an
  intermediate build with path-aware feedback, a single Rust → Rust
  skew run fell to 33.594 Mbit/s. With diagnostic logging still enabled,
  [three more runs](feedback/small-buffer.csv) gave a median of 64.036.
  Asking the OS for the same 8 MiB socket buffers as Go raised the
  [five-run median](feedback/tuned-buffer.csv) to 218.418. The OS may
  cap this request. After removing logging and offering only the work
  eligible for each path, the [12-run repeat](feedback/skew-repeat.csv)
  gave medians of 269.068, 210.457, 244.875 and 221.373 Mbit/s. Large
  packets used the faster upload leg 84.1%, 70.3%, 90.6% and 77.1% of
  the time and the faster download leg 92.0%, 89.5%, 75.8% and 87.0%.
  Rust → Rust favored the faster return leg in 12/12 trials, up from
  0/10. Rust → Go favored the faster upload leg in 10/12. The host-wide
  UDP receive-buffer error counter grew by 161 during this repeat. No
  pair lost application bytes in any of the 48 transfers.
- [Automatic size discovery](reach/summary.csv) matched 6,144 Go
  interval classifications and 1,280 bitmap transitions. With only
  downstream lengths 393–536 missing, all four combinations received
  eight previously blocked payloads after 15.877, 17.021, 15.907 and
  15.873 seconds. Adding a 1,273-byte ceiling took 26.704, 27.213,
  28.574 and 26.712 seconds. The [fresh echo checks](reach/discovery.csv)
  after these eight surveys delivered 408/408 messages with zero drops,
  and the measured downlink maximum was exact in every case.
  [Increasing loss density](reach/dense.csv) to six 410-byte messages
  per five controls exposed a difference. Go servers recovered after
  29.734 and 34.981 seconds. Both Rust server cases timed out at 90
  seconds, returning 3,970/8,738 and 3,975/8,740 search messages.
  All configured-profile and upper-bound-only cases passed. The same
  classifier can see different evidence when report timing differs.
- [Report requests](reports/summary.csv) matched 120 Go retry times
  and 441 report thresholds. The [same dense case](reports/dense.csv)
  now took 18.023, 18.913, 17.600 and 15.790 seconds. All 204 subsequent
  echoes passed. Ordinary and combined surveys passed as well. A change
  to report timing alters the lengths and counts in each interval. This
  does not guarantee detection on arbitrary traffic. Under permanent
  interruption one Rust → Go trial took 68.335 ms to see a reply on
  the surviving path. In [ten skewed trials](reports/skew-repeat.csv)
  Rust → Go chose the lower-delay path for the majority of traffic in
  five uploads and eight downloads. Rust → Rust did so in all ten. Go →
  Rust clean short throughput was 115.794 Mbit/s vs 170.196 for Go → Go.
- [Narrower sessions](shrinking/summary.csv) first hit a Rust → Go
  replacement error after [nine complete trials](shrinking/before.csv).
  Both successors rejected packets above 948 bytes. With lazy splitting
  and a change from whole to half repairs, all [36 pressure trials](shrinking/pressure.csv)
  passed. Smaller discarded 5,169 oversize packets and delivered replies
  at 94.226, 157.111, 89.698 and 107.889 Mbit/s. Late delivered 11,626
  large packets from retired paths. Cutover discarded 9,938 packets and
  the median of the longest application gaps was 19.237, 123.152, 36.065
  and 211.530 ms. Rust clients can stall longer after a hard cut even
  when the relay is already seeing replies on the successor.
- [Compact packet tails](compact/summary.csv) matched 560 Go
  source encodings and 384 repair encodings. Two early loss tests hit
  a 1-byte overflow at the 128-packet watermark boundary. Accounting for
  the actual header fixed it. [Four extra sweeps](compact/boundary-repeat.csv)
  then passed 96/96 short transfers. Clean median upload packet counts
  fell from 306 to 232 for Rust → Go and 311 to 233 for Rust → Rust.
  Across 48 Rust-client runs in the ordinary migration, pressure and
  two-path suites, 290,709/302,729 sources and 16,479/16,479 repairs
  used the compact forms. Maximum group sizes ranged from 64 to 256.
  Application pauses under hard cutover were still long at 138.673 and
  261.777 ms for Rust → Go and Rust → Rust, versus 29.569 ms for Go → Go.
- [Burst pacing](burst/summary.csv) matched 768 reference states
  including held rates, retrials, queue growth and partial reports.
  [24 single-stream trials](burst/bursts.csv) validated 384 replies.
  Clean first-request medians were 12.668, 21.213, 21.675 and 21.419 ms.
  Median request times were 12.044, 11.9775, 12.051 and 11.967 ms.
  After three losses per direction, the median maximum request time was
  27.695, 27.725, 26.638 and 26.538 ms. All 12 Rust-client measurements
  had 15 completed short-write samples by EOF. The hard cut still had a
  median maximum read gap of 189.744 ms for Rust → Rust.
- [Initial RTT](initial/summary.csv) matched 8 handshake seeds and
  1,024 updates of SRTT, variation and one-way timing, including idle
  gaps. In [80 extra trials](initial/requests-repeat.csv), clean first
  requests took 12.594, 12.4365, 12.189 and 12.0275 ms (median of ten).
  All 40 Rust-client trials learned 16 samples by EOF. Each direction
  delivered 3,456 UDP echoes. [Hard cuts](initial/pressure.csv) still
  produced median maximum read gaps of 26.837, 128.883, 28.671 and
  158.441 ms. In the [asymmetric rerun](initial/skew-repeat.csv),
  Rust → Go favored the fast path in 7/10 uploads and 8/10 downloads.
- [Resizing](resizing/summary.csv) matched 85 controller states with
  changing 508, 948, 1,273, 1,452 and 2,048 byte ceilings. Window and
  rate, BDP and bandwidth were compared through startup and probing.
  Both paths changed size on a peer declaration even when a temporary
  exclusion reduced the application payload further. Migration to a
  smaller path delivered 81.279, 199.309, 89.721 and 168.445 Mbit/s.
  [40 additional hard cuts](resizing/cutover-repeat.csv) discarded
  40,662 old-session packets. Median maximum read gaps were 19.268,
  115.262, 31.996 and 183.918 ms. [40 additional asymmetric transfers](resizing/skew-repeat.csv)
  all finished. Rust → Go favored the fast path on 8/10 runs each way.
- [Vector recovery](vector/summary.csv) matched every coded byte. At
  256 erased packets split into halves, median encode/decode time was
  [6.412/10.692 ms](vector/recovery.csv) on Rust, 1.755/7.496 ms on Go
  and [60.192/85.871 ms](vector/portable.csv) on scalar Rust.
  [40 hard cuts](vector/cutover-repeat.csv) discarded 43,233 old-session
  packets. Median maximum read gaps were 23.983, 28.272, 17.094 and
  35.251 ms. Rust → Rust went from 84.895 to 191.985 Mbit/s across the
  two runs of this fixture. One [extra skew run](vector/skew-incomplete.csv)
  stopped after 12 trials with an unexpected downlink path 1 in the
  fourth Go → Go trial. The strict port/ID test now prints more context.
  A [fresh 40-trial run](vector/skew-repeat.csv) passed the same check.
- [Route quality](unforced/summary.csv) matched 768 updates of two
  populations and the associated FEC counters, including 23-second
  gaps, explicit capacity probes and late arrivals. [Direction reversal](unforced/directions.csv)
  delivered 800/800 per pair. Each last second used the fast path 100/100
  in both directions. During [a 4-second cut](unforced/failover.csv)
  353, 348, 349 and 345 of 400 datagrams returned, including the last
  100 of each run, followed by 600/600. [Skewed Streams](unforced/skew-repeat.csv)
  preferred the fast leg in 10/10, 9/10, 10/10 and 10/10 uploads, and
  10/10, 10/10, 10/10 and 9/10 downloads.
- [Alternate deliveries](copies/summary.csv) matched 512 selections.
  [Ten more runs per case](copies/quick-repeat.csv) verified 1,280 short
  replies and all stream ends. Median p50 with no loss was 8.633, 8.572,
  8.532 and 8.474 ms. Median maximum under loss was 29.513, 32.132,
  38.586 and 41.872 ms. The Rust server still showed a longer tail here.
  In [40 more skewed transfers](copies/skew-repeat.csv) the faster path
  carried 87.7%, 77.1%, 77.2% and 91.2% of large uploads, and 83.6%,
  78.6%, 87.4% and 75.1% of large downloads.
- [Short-lived datagram stripes](brief/summary.csv) matched 256 close
  deadlines, 240 conditional repair budgets and the lifetime of three
  packets sent by the Go engine. A [forward-only experiment](brief/forward-only-incomplete.csv)
  stopped on the second Rust → Rust serial run after 15 seconds.
  The Go send path marks even pure datagram members for repair for
  up to one second. With that correction, all four pairs returned
  192/192 burst echoes and 192/192 serial echoes in the regular batch.
  [Ten more bursts](brief/brief-repeat.csv) and [ten serial runs](brief/serial-repeat.csv)
  per pair returned 5,120/5,120 datagrams, with 320 packets deliberately
  dropped across the two tests. Rust → Go and Rust → Rust sent 320
  source packets each for the extra bursts and 79 and 90 repairs.
  Their clients rebuilt 19 and 20 incoming packets respectively.
- [Separate flight accounting](flight/summary.csv) matched 512 contiguous
  TALLY settlements and 512 datagram admission decisions. Comparing
  [five extra runs before](flight/mixed-before.csv) and
  [after](flight/mixed-repeat.csv), median maximum UDP request time with
  loss changed from 49.007, 42.660, 42.491 and 58.578 ms to 49.886,
  43.058, 44.353 and 59.176 ms. These measurements show no consistent
  latency win. Window isolation is also checked with a full path in a
  deterministic test. The [first migration run](flight/migration-incomplete.csv)
  stopped at Rust → Rust, clean trial 2. Its third session carried only
  3 large uploads, though 881 large replies and all application bytes
  arrived. After reserving end-of-transfer work, [the full set](flight/migration.csv)
  passed the original threshold. Every final session carried at least
  572 large uploads and 1,570 large replies.
- [Timed repair probes](probes/summary.csv) matched 512 multi-path timers
  and 44 loss-dependent repair counts. Delivery progress now resets
  backoff without deferring a pending probe. Compared with the
  [preceding regular batch](flight/quick.csv) the median maximum with
  losses dropped from 38.552 to 24.136 ms for Go → Rust and from 41.914
  to 25.651 ms for Rust → Rust. [Ten extra runs](probes/quick-repeat.csv)
  measured 29.495, 29.701, 24.096 and 25.635 ms with loss. With
  [120 ms of silence](probes/pause-repeat.csv) all 640 requests completed.
  Median maxima were 191.107, 189.934, 129.612 and 132.253 ms.
  Go → Rust varied between 129.350 and 250.315 ms, including the pause.
- [Pacing and sender supply](supply/summary.csv) matched 512 Go
  application-limited decisions and 512 pacing margins. [Direction
  reversals](supply/directions.csv) delivered 800/800 per pair. All
  four pairs chose the faster path in each direction for the last
  100 requests in each half. [Outages](supply/failover.csv) delivered
  353, 347, 349 and 346 out of 400 with a path down. All pairs
  delivered the last 100 and the next 600 after restoration. Under
  [forced session cutover](supply/pressure.csv) throughput medians
  were 90.484, 210.397, 89.925 and 222.241 Mbit/s.
- [Shared UDP pacing budget](bucket/summary.csv) matched 1,024 Go
  delay, debit and discard decisions. [Before pacing changes](bucket/before.csv)
  overload delivered 4,097, 1,848, 4,495 and 1,859 out of 4,500. Both
  Rust client pairs recovered 852/1,200 in the following phase.
  [Charging the full write](bucket/load.csv) delivered 4,500, 4,500,
  4,500 and 4,486. Recovery phases all reached 1,200/1,200. Cost was
  high. The two Rust clients attempted 19,675,593 and 19,778,385 bytes
  upstream during overload. Recovery P95 medians were 12.590, 316.756,
  13.741 and 155.484 ms.
- [Sliding FEC under congestion](weather/summary.csv) matched 2,048
  line estimates plus 1,024 repair budgets and 1,024 thinning decisions.
  [The same load](weather/load.csv) delivered all 4,500 overload echoes
  and all 1,200 recovery echoes for each pair. Across the three overload
  runs Rust → Go attempted 8,926,825 upstream bytes, compared with
  19,675,593 in [the preceding batch](bucket/load.csv). Rust → Rust
  dropped from 19,778,385 to 7,973,973. Median recovery P95 was
  17.569, 18.324, 11.268 and 15.922 ms. This fixture counts replies
  up to 1.5 seconds after overload, so full delivery can still mean
  a long wait. Median P95 during overload was 946.474, 761.441,
  788.922 and 436.522 ms.
- [Reliable short replies during a transfer](interactive/summary.csv)
  matched 512 Go priorities, stripe timers, confidence choices and
  markers. In [the reference runs](interactive/before.csv) Rust → Go
  and Rust → Rust short request p50 with loss was 46.529 and 33.190 ms.
  [With separate coding](interactive/rpc.csv) it was 22.868 and 21.377 ms.
  Go → Go and Go → Rust recorded 22.487 and 19.592 ms. All 192 loss-case
  requests overlapped the bulk transfer. In clean runs Rust clients
  still had 53.536 and 54.450 ms p50, with 33/48 replies overlapping
  in each direction. Go clients had 30.463 and 23.872 ms with 48/48
  overlapping. Lower latency in the loss case does not establish a
  general improvement.
- [Lost paths](depart/summary.csv) matched 1,024 repair decisions.
  [Two successive lane outages](depart/swap.csv) delivered 96 MiB
  despite 9,089 drops, with median maximum client read gaps of 106.048,
  269.582, 329.793 and 183.768 ms. The [previous scheduler](depart/before.csv)
  had 107.053, 161.754, 282.891 and 207.173 ms. Results vary with
  the timing of recovery. There was no consistent speedup. A separate
  [explicit outage](depart/outage.csv) test discarded 13,089 old-path
  packets and completed all 24 handovers. Median rates were 99.264,
  207.425, 90.631 and 215.052 Mbit/s.
- [Feedback timing](clock/summary.csv) matched the Go estimator on
  7,835 delivery samples across eight synthetic packet trains. Both sides
  choose the same starting bandwidth probe phase in the trace only. The
  [40 repeated short-request tests](clock/rpc-repeat.csv) still showed
  higher latency without loss. Client p50 medians were 27.198, 53.542,
  23.330 and 54.137 ms. A matching estimator alone did not resolve it.
- [End-of-burst repairs](quiet/summary.csv) matched 1,024 Go pause timers
  and 4,096 repair budgets, including acknowledgements of previously sent
  symbols. With a full byte window, only the current lane's open group
  closes. The [RPC repeat](quiet/rpc-repeat.csv) showed a regression in
  the loss case. The Rust client p50 medians rose to 54.783 and 34.036 ms.
  In an [interrupted run](quiet/quick-incomplete.csv) the first Go → Go
  loss trial observed a path-1 packet on the path-0 port. That trial
  produced no row. The entire batch was repeated with the same assertions.
- [Combined delivery reports](owed/summary.csv) matched 1,024
  reservations. Across [five repeats](owed/rpc-repeat.csv) per pair
  and case, Rust → Go and Rust → Rust clean p50 medians went from
  53.534 and 54.134 to 18.592 and 15.033 ms. Clean overlap rose from
  55 to 80 of 80 replies in both. Compared with the
  [instrumented baseline](owed/before.csv), median upstream small packet
  counts went from 1,400 and 1,334 to 48 and 10. Maximum simulated upload
  queue medians fell from 93.929 and 92.554 to 25.071 and 26.012 ms.
  With periodic loss, p50 medians were 22.133, 18.933, 23.553 and 16.966 ms.
- [Queued handovers](series/summary.csv) matched 4,096 upstream queue
  decisions. A [pre-fix trial](series/opening-incomplete.csv) that lost
  only short opening packets stopped when the Rust server rejected its
  257th pending packet. With the byte limit, [48 transfers](series/series.csv)
  completed 240 switches and verified 384 MiB across the four pairings.
  The opening runs lost 105 additional packets. Rust queues peaked at
  756 packets and 1,035,435 bytes with zero drops. Median goodput during
  those runs was 86.556, 175.430, 84.044 and 161.273 Mbit/s. With changing
  ceilings, median longest application gaps were 39.989, 51.055, 28.804
  and 51.314 ms.
- [Helper paths](helpers/summary.csv) matched 1,024 three-path scheduling
  choices. The [direction change](helpers/flip.csv) returned 160 MiB
  in 20 runs. Rust clients used helpers for 1,914 sources and 48 repairs.
  Throughput medians were 40.808, 42.899, 43.142 and 43.020 Mbit/s
  ([before](helpers/before.csv) 42.593, 43.645, 43.133 and 43.416).
  In the second half, fast-path shares were 18.1%, 20.9%, 18.0% and
  12.9% upstream, 100%, 99.3%, 100% and 99.8% downstream. Both clients
  kept most bulk uploads on the original path. In the [RPC repeat](helpers/rpc-repeat.csv)
  all 640 short replies overlapped bulk work and clean p50 medians were
  26.029, 18.180, 22.560 and 13.984 ms.
- [Overdue reports](ceiling/summary.csv) matched 1,536 alarm and answer
  intervals. All [32 stages](ceiling/step.csv) passed. At 948 bytes
  first upstream matches took 332.253, 248.757, 249.137 and 331.333 ms.
  The [baseline](ceiling/baseline.csv) took 714.722 and 714.508 ms for
  Rust clients. Downstream Rust senders improved from 725.783 and 725.402
  to 291.771 and 292.173 ms, close to the Go senders' 292.421 and
  292.891 ms. The restored ceiling appeared after 0.237–0.254 s on the
  two uploads that lost 53 packets at 948 bytes, and 29.737–29.748 s
  on those that lost 47. Recheck timing remains sensitive to loss.
  The separate dense size-band survey needed 43.534 s on Rust → Rust.
- [Paths after a rest](idle/summary.csv) matched 2,048 sets and stale
  masks. Across [16 transfers](idle/rest.csv) the application verified
  256 short responses. Every Rust responder marked the disconnected path
  stale. With path zero cut the median slowest request after the pause
  took 8.748, 617.864, 23.166 and 8.519 ms. With path one cut the values
  were 360.191, 25.129, 23.146 and 8.542 ms. The separate [dense survey](idle/dense.csv)
  timed out after 90 s on Rust → Rust twice, including a [repeat](idle/dense-repeat.csv).
  Both records are retained. The ordinary band and combined cases passed.
- [Quiet response probes](lull/summary.csv) matched 2,048 timer checks.
  In [24 transfers](lull/rest.csv) all 384 requests completed. The 12
  Rust initiators emitted 85 idle PINGs. The median worst latency after
  the pause was 8.733, 24.071, 23.113 and 8.548 ms with path zero cut
  and 441.613, 25.082, 23.088 and 8.551 ms with path one cut. The
  independent [dense UDP survey](lull/dense.csv) still exceeded 90 s on
  Rust → Rust. Go → Rust needed 79.756 s.
- [Path questions and feedback](watch/summary.csv) matched 2,048 inbound
  loss measurements and 2,048 question deadlines. On the [dense band](watch/dense.csv)
  the four peers took 23.978, 15.319, 23.681 and 17.108 s, followed by
  204 verified replies. A report for a KEEP can wait for returning data.
  The [first](watch/step-incomplete.csv) and [second](watch/step-repeat-incomplete.csv)
  builds with delayed reports but no UDP piggyback both missed 948 bytes
  on Rust → Rust downloads, reaching 947 and delivering 1,747 of 1,758
  and 1,741 of 1,752 requests. With piggyback, the [repeat](watch/ride.csv)
  and [formal matrix](watch/step.csv) each passed all 32 strict stages.
  First downstream packets at 948 bytes took 292.404, 292.471, 291.666 and
  291.762 ms in the latter. The [first lane run](watch/lanes-incomplete.csv)
  stopped on Go → Go, third skew trial. An initial 68-byte path-one
  packet arrived via port zero. All 36 trials passed on an unchanged rerun.
  A stale lane's penalty now uses the remote clock origin. Compare the
  [original](watch/before-offset.csv) and [adjusted](watch/offset.csv)
  clock tests. This deliberately avoids ranking a stale lane earlier
  just because the compact feedback clock starts above one hour.
  [After a pause](watch/rest.csv) on path one the medians of the slowest
  replies were 477.633, 499.747, 8.661 and 8.606 ms. Rust → Rust [bulk
  cuts](watch/lanes.csv) were slower than the preceding batch, falling
  from 329.694 to 106.560 Mbit/s in this three-trial sample.
- [UDP keepalive selection](keep/summary.csv) matched 2,048 Go timer
  and path choices. In [24 one-way trials](keep/beat.csv), 3,072 messages
  and all final echoes passed on stable ports. With downloads, the total
  small upstream counts over three trials were 44, 44, 56 and 63, with
  maximum gaps of 322.222, 326.524, 326.256 and 326.121 ms. The two Rust
  clients had sent zero such packets on the [baseline](keep/before.csv).
  During uploads the counts were 0, 0, 0 and 2, compared with all zero
  on the [repeat](keep/repeat.csv). [Asymmetric paths](keep/directions.csv)
  echoed 800/800 per pair. [Path zero outages](keep/failover.csv) echoed
  354, 364, 354 and 361 of 400, then 600/600 per pair on recovery.
  The [first quick test](keep/quick-incomplete.csv) stopped after 12 trials.
  In Go → Go the reply for path one arrived through port zero during
  the second loss trial. All 24 trials passed on an unchanged rerun.
- [Versioned declarations](declare/summary.csv) matched 2,560 Go field
  batches including retry times and confirmation versions. Across
  [36 trials](declare/shape.csv) the median delays after one drop were
  20.196 / 20.007 / 20.201 / 21.000 ms. After three drops they were
  141.043 / 142.996 / 141.039 / 143.020 ms. With traffic starting early
  they were 7.436 / 7.032 / 7.479 / 8.007 ms. All 1,152 replies passed
  including [60 additional trials](declare/shape-stress.csv).
  [Repeated handovers](declare/series.csv) delivered 192 MiB through 120
  replacements with 89 opening drops and no Rust receive queue drops.
  [Additional dense discovery](declare/say-dense.csv) passed all 204 checks.
- [Repeated reports](repeat/summary.csv) matched 4,096 feedback decisions,
  2,048 report masks and 256 additional inactive path checks. In an
  [alternating Rust→Rust test](repeat/alternating-ready-reset.csv), treating
  silence as MTU evidence only on a single path reduced the median maximum
  read gap from 336.368 to 139.553 ms and raised the number meeting the
  post-cut packet minimum from 6/8 to 8/8. The earlier
  [swap attempt](repeat/initial-swap-incomplete.csv) stopped on the eighth
  transfer with 348 large uploads after the second cut. The final
  [swap](repeat/swap.csv) passed 20/20. The [fixed cuts](repeat/fixed.csv)
  passed 64/64, with 2, 3, 1 and 2 pauses over 100 ms on path 0 and 1, 0, 0
  and 0 on path 1. The [size steps](repeat/step.csv) passed 32/32.
  Three earlier lane attempts stopped when Go sent path 1 on port 0
  (62, 46 and 46 bytes). Another stopped on an unexpected session during
  Go→Rust startup. See the four lanes CSVs ending in `incomplete`.
  The same strict lane checks passed on the rerun. A second timeout
  probe can take another current path in Rust.
- [Moving under load](place/summary.csv) matched 5,120 declaration
  transitions including PLACE. The first [notice loss](place/unversioned.csv)
  and [proof loss](place/proof-before.csv) runs stopped during Rust→Rust
  replacement when a provisional size limit excluded outstanding repairs.
  With the permanent repair limit and versioned reminders,
  [40 transfers](place/reminders.csv) finished. Reserving space on data for
  an unconfirmed proof reduced the Rust→Rust median first reply from
  [18.411](place/proof-none.csv) to [8.750 ms](place/proof-after.csv)
  and peak waiting packets from 34 to 1 in the proof case.
  The [six-session runs](place/series.csv) completed 72 transfers and 360
  handovers with 12,027 opening losses. Rust server queues peaked at
  65 packets and 91,703 bytes with zero drops. When uploads of 58 bytes
  or more were blocked for 160 ms, median first replies were 181.972,
  182.543, 176.258 and 173.970 ms. Blocking only 58–599 byte uploads
  for 100 ms still caused median maximum read gaps of 115.541 and
  131.188 ms on the two Rust server combinations.
- [Idle upload watermark](mark/summary.csv) matched 4,096 timer decisions.
  [Sixteen initial trials](mark/credit-boundary.csv) hit the credit
  boundary at 1 MiB, obscuring the final stripe. With 72 KiB per write,
  the [control](mark/control.csv) disables only the Rust initiator's
  watermark tracker. Its Rust→Rust median stayed at 74,314 retained bytes
  after 2.2 seconds in the clean case. With tracking enabled,
  [24 transfers](mark/retain.csv) verified 27 MiB with 72 induced losses.
  In the clean case both clients released 53 sources and 74,314 bytes
  on the Rust server. Median first upload during the gap was at
  1,440.279, 1,226.029, 1,473.545 and 1,478.049 ms. Median request nine
  took 9.774, 9.549, 9.805 and 9.374 ms. Rust sent one watermark PING
  per clean run. Other traffic had already cleared the large stripe
  by the early sample in the loss case.
- [Opening each path](opening/summary.csv) matched 512 Go KEEP answer
  decisions. An [initial run](opening/before-secondary-incomplete.csv)
  stopped after an opening loss left one large upload on the spare socket.
  The contact test now measures control traffic and large packets separately.
  Existing skew and cut requirements did not change. Compared with
  [the previous sender](opening/before-open.csv), requesting feedback on
  first flush reduced the Rust sender's median time to contact from 10.120
  ms to 0.040 and 0.038 ms with Go and Rust servers respectively.
  [Opening only](opening/after-open.csv) left Go→Rust at 29.798 ms for
  the first reply. Returning [explicit answers](opening/explicit.csv)
  on the requested socket reduced this to 2.621 ms. The
  [64 final trials](opening/contact.csv) recorded 2.635, 2.695, 2.615 and
  2.663 ms for that reply, or 23.068, 12.680, 23.199 and 12.649 ms after
  the first upload was lost. All [12 swaps](opening/swap.csv) finished.
  Their median maximum read gaps were 266.767, 274.399, 612.669 and
  458.972 ms. Fast contact alone offers no bound on outage recovery.
- [Reviewing stripe gaps](review/summary.csv) matched 8,192 decisions
  about unreported members of interleaved groups and 4,096 reactive repair
  counts. The previous rules differed in 4,082 and 1,329 cases respectively.
  [Earlier code](review/before.csv), [group changes](review/gaps-dev.csv)
  and [both changes](review/gaps-both.csv) isolate the two steps. Median
  repair counts for Rust clients went from 508 and 427.5 to 415.5 and 397
  in those runs. In [40 final trials](review/gaps.csv) with 8,281 lost
  and 4,099 delayed packets, all 320 MiB were returned correctly. Median
  throughput was 256.797, 288.356, 314.594 and 317.048 Mbit/s and median
  maximum read gaps were 2.466, 2.673, 2.762 and 2.244 ms.
  [All 360 additional handovers](review/series.csv) completed.
- [Changing the reverse path limit](carry/summary.csv) matched 1,024 Go
  evaluation times and 7,680 declaration batches including CARRY. An
  [immediate update](carry/immediate.csv) on Rust servers skipped the
  [usual evaluation interval](carry/interval.csv). In the final
  [48,000 exchanges](carry/limits.csv), the median time to the last reply
  on the secondary return path under the cap was 150.569, 164.199,
  140.685 and 160.782 ms. Every final 256-reply sample had a 128/128
  split before and after the cap and a 256/0 split under the cap.
  [40 path openings](carry/contact.csv) and [12 reversals](carry/flip.csv)
  completed. Late fast-path shares on reversal were only 6.2%, 26.9%,
  13.2% and 17.6% on uploads, versus 100%, 99.2%, 100% and 100% on
  replies. This test checks data and records which path carried it.
- [Paired loss histories](paired/summary.csv) matched 8,192 Go path sets
  and steady paths and 12,288 interval estimates. Using whole histories
  in the 6,144 new comparisons changed 1,490 results. With the
  [earlier selection policy](paired/before.csv), the two Rust senders
  moved to path 1 even when the initial loss had stopped. In the
  [24 final trials](paired/overlap.csv) all 144,000 exchanges passed.
  When losses stopped before the join, median overall loss on path 0
  remained 4.498%, 4.479%, 4.488% and 4.466% but paired loss was zero.
  All 5,000 later uploads stayed on path 0. With ongoing loss the paired
  estimates were 25.066%, 25.079%, 25.056% and 25.098%. All last 512
  uploads moved to path 1. [36,000 more requests](paired/limits.csv) and
  [16 reversals](paired/flip.csv) completed.
  A Go client could not bind its reserved port in the first
  [discovery run](paired/discovery-bind-incomplete.csv). The profile
  fixture now reserves listener ports below this host's ephemeral range.
  Repeated profiles and both regular discovery cases passed. The separate
  [dense test](paired/dense.csv) took 16.424, 16.474 and 43.909 s and
  Rust→Rust timed out after 90 s (3,980/8,752 search responses).
- [Checking startup loss](line/summary.csv) matched 12,288 Go transitions
  across 1,024 histories, including 5,051 differences in the preceding
  build. The 60 [stress transfers](line/rate.csv) delivered 480 MiB.
  Median goodput was 56.128 / 57.115 / 56.872 / 57.613 Mbit/s without
  loss, 38.842 / 36.050 / 34.290 / 30.845 under random loss, and
  48.193 / 44.549 / 48.539 / 46.943 with a 32 KiB FIFO. The preceding
  [36 runs](line/before.csv) lack the new controller fields.
  [UDP overload](line/load.csv) returned 4,500 of 4,500 payloads per
  pairing. Rust to Rust again timed out on the separate [dense size
  filter](line/dense.csv) at 90 s with 3,985 of 8,766 replies.
- [Probe completion](probeclock/summary.csv) matched all 24,576 Go
  decisions after fixing the drain interval, pausing, and the signal to
  start trying an additional path. 9,074 states previously differed
  before comparing the new completion time. During [direction swaps](probeclock/flip.csv),
  the last 1,024 large uploads used the faster path 44.9 / 21.2 / 48.3 /
  21.3% of the time. For replies this was 90.7 / 93.2 / 84.2 / 100.0%.
  The [random loss](probeclock/rate.csv) medians were 37.778 / 36.725 /
  35.699 / 29.870 Mbit/s. The single controller comparison does not
  predict the multipath split or the resulting throughput.
  All 12 [alternating outages](probeclock/swap.csv) completed. Median
  longest gaps were 112.616 / 102.263 / 148.308 / 450.949 ms.
- [Trial intervals](rounds/summary.csv) matched 12,288 Go results, including
  11,429 states that had differed when measured without independent
  receiver clocks. For [40 transfers](rounds/together.csv) with 16 streams
  each, shared service reached 28.206 / 28.970 / 28.315 / 28.931 Mbit/s.
  With independent service the medians were 43.980 / 42.007 / 45.878 /
  43.546 Mbit/s. Median minority upload shares went from
  2.12 / 1.99 / 1.62 / 1.80% to 42.35 / 41.47 / 42.41 / 40.92%.
  Separate tests [exchange the fast routes](rounds/flip.csv),
  [disconnect each in turn](rounds/swap.csv) or
  [delay and discard selected packets](rounds/gaps.csv).
- [Size survey trigger](hint/summary.csv) matched the original 6,144
  classifications and 60 active Go surveys. A Rust-specific, additional
  trigger handles ambiguous consecutive missing sizes. A 12,000-case
  enumeration checked when packet counts and aggregate bytes can explain
  the missing data another way. The [instrumented baseline](hint/instrumented.csv)
  is a diagnostic run before this change using temporary length logging
  on the server. The [four repetitions](hint/repeat.csv) on the new
  build had detection medians of 29.868 / 17.306 / 15.891 / 16.526 s.
  All 816 fresh messages after detection passed. The Rust to Rust median
  here is a property of this size mix and report timing. Earlier timeouts
  are retained in their original runs.
  The [additional run](hint/dense.csv) detected the band after
  24.781 / 21.977 / 17.613 / 15.790 s. All four [MTU tests](hint/mtu.csv)
  settled at 1,273 bytes with ten distinct replies apiece. Reproduce
  the repeated test with `python3 -B interop/discovery.py out.csv dense --repeat 4`.
- [Send classifications](timing/summary.csv) matched 16,384 classifications,
  pacing rates and cycle eligibility checks. Earlier 6,027 results differed,
  including 5,259 gain buckets and 864 path probe flags. All 7,835 delivery
  samples in the existing feedback check still matched. The [36 transfers](timing/rate.csv)
  delivered 288 MiB through 31,498 induced drops. Throughput medians
  in Mbit/s were 56.481 / 57.209 / 57.035 / 57.676 on clear links,
  37.086 / 36.188 / 34.299 / 31.247 with random loss, and
  48.841 / 44.915 / 41.315 / 42.587 under FIFO overflow.
  All [24 interactive transfers](timing/rpc.csv) passed.
- [Initial repair budget](basis/summary.csv) matched 4,096 combinations
  with and without forward measurements. Including reverse history for
  unmeasured paths fixed 810 estimates, 764 repair grants and 624 probe
  counts. Across [20 transfers with gaps](basis/gaps.csv), 4,146 packets
  were discarded and 2,047 deliberately delayed. Median goodput was
  238.950 / 251.950 / 299.687 / 336.422 Mbit/s. In [36 handover runs](basis/series.csv),
  all 288 MiB survived 180 session changes and 8,638 opening drops.
  No Rust server reported a stream queue drop. Median goodput for
  shrinking paths was 68.684 / 114.120 / 75.342 / 123.801 Mbit/s.
- [Returning paths](rejoin/summary.csv) now exclude the outage from
  the loss interval. Before this change, 2,039 cumulative packet counts
  and 306 loss weights differed in the first 2,048 samples.
  `./interop/compare-rejoin.sh` matched all 4,096 samples, including
  154 returns where the highest counter stayed fixed and the received
  count rose. These late replies interrupt a pending rate trial without
  taking another RTT sample. The [recovery check](rejoin/recovery.csv)
  matched 1,315,310 coded bytes over ten patterns.
  The full matrix ran before the late-reply adjustment. The
  [four-pair recheck](rejoin/core.csv) and the
  [alternating outages](rejoin/swap.csv) used the final build.
  In the three [survey](rejoin/discovery.csv) and [dense](rejoin/dense.csv)
  scenarios, all 612 fresh messages came back after calibration.
  All 16 alternating-outage trials delivered 8 MiB each through 10,971
  induced drops in total. Each retained a single session on two ports.
  Median longest gaps between application reads were 116.495 / 253.752 /
  207.302 / 462.702 ms in pair order. The [previous build](rejoin/before.csv)
  recorded 114.604 / 461.421 / 332.694 / 610.646 ms with the same
  four trials per pair and extra timing logs in the fixture. The spread
  between runs limits conclusions about changes in performance.
  Reproduce with `python3 -B interop/lanes.py out.csv 4 swap`.

## Migration fixture

From the migration batch onward, run `python3 interop/migrate.py out.csv`
after building the examples and the Go fixture. Sixteen simultaneous flows
each verify 512 KiB and EOF. The applications limit outstanding bytes per
flow to 128 KiB. Switches start after a quarter and two thirds of the
total replies. The Go application uses relay.NewMultiClient and SwitchTo.
The Rust application uses StreamPeer. Each switch starts a new session to
the same service. The proxy checks three distinct client ports and session
IDs, each carrying at least 16 large packets in each direction. It drops
every 512th packet of 800 bytes or more per direction in the loss case.
From the flight batch both clients cap each flow at 288 KiB until the
first switch has committed and 480 KiB until the second has committed.
This leaves meaningful upload work after each handshake even when a
worker is delayed. Per-session counts in the migration fixture exclude
the intentional drops. The minimum traffic check is unchanged.
Columns `gap1_ms` and `gap2_ms` measure time at the proxy from the last large reply of one
session to the first of its successor, counting overlap as zero. These
measurements do not include any later application delivery delays.

From the shrinking batch, `max_read_gap_ms` is the largest time between
two nonempty reads at the client across all 16 flows, for the entire
transfer. It excludes the initial wait and the time to final EOF. Go
times Read returns and Rust times Data events. Neither measurement is
a per-flow latency bound.

`python3 interop/pressure.py out.csv` keeps these checks and starts
measuring on the first upload of at least 600 bytes on each new port.
Handshake packets pass directly. Subsequent traffic is queued for 8, 4
and 2 ms per direction on the first, second and third data paths. Every
256th packet of at least 600 bytes per direction is dropped unless already
rejected for size. The late case delivers delayed packets from retired
paths. Cutover discards them. Smaller delivers them while rejecting
packets above 948 bytes on both replacement paths. Three runs per pair
and scenario verify 288 MiB of replies over 72 session changes.

For an explicit failure notification, run
`python3 interop/pressure.py out.csv 3 outage`. This uses the cutover
fixture. Rust endpoints call replace_after_outage, while Go endpoints
use SwitchTo as before. The two extra Rust columns count departed lanes
and replacement symbols scheduled before accounting for later feedback.
Scheduled work can be cancelled and can exceed the number sent.

`python3 interop/lanes.py out.csv 3 swap` removes the busiest upload
path in both directions after 768 large replies, restores it after
1,792 and blocks the other path at 3,328. Each path adds 4 ms per
direction and caps delivery at 4 MB/s per direction. Both outages must
leave at least 512 large packets in each direction on the surviving
path within the same session. The first outage has a separate set of
counters prefixed with `first_`.

From the compact batch, the migration and two-port CSV files also
record client-side Rust encoder counts. The Go relay does not publish
the corresponding counters through this fixture, so Go client rows
leave them blank. `rust_max_group` counts members in the largest
closed stripe. `rust_compact_sources` counts LAST frames.
`rust_compact_repairs` includes LREPAIR for either coding layout.
`rust_whole` counts repairs whose source packets were coded whole.
`rust_halved` counts changes of layout on already closed stripes. A
stripe first closed as halves does not contribute to that column.

For five changes per transfer, run
`python3 -B interop/pressure.py out.csv 3 series late cutover smaller opening`.
Each of six sessions uses its own UDP port. The handover thresholds are
multiples of 80 KiB per flow and the offered data advances in stages to
keep all six sessions busy. One-way delays are 8, 4, 2, 6, 3 and 5 ms.
The smaller case applies ceilings of 1,452, 948, 1,273, 1,024, 1,452 and
948 bytes. The opening case loses the first nonzero-SID upload of at
least 58 bytes on each replacement, then 58–599 byte uploads for up to
4 ms until bulk data arrives. The first flight can include data. Queue
columns show maxima across the five replacement sessions for Rust servers.
Each session must deliver at least 16 large packets in both directions
and server-side queue drops must remain zero when measured.

For longer interruptions, run
`python3 -B interop/pressure.py out.csv 3 series opening proof deaf notices smaller cutover`.
After the first discarded packet on a replacement port, proof continues
to discard uploads of 58–599 bytes until a large reply is forwarded
or 250 ms elapse. Notices discards the same sizes for 100 ms even
when a reply arrives. Deaf discards every upload of at least 58 bytes
for 160 ms. The proxy classifies by size and direction only. Each
`resumeN_ms` measures from the first discard on port N to its first
forwarded reply of 600 bytes or more. Intervals include propagation
delay after the first large upload and may overlap old-session traffic.

## Idle stripe retention

Run `python3 -B interop/retain.py out.csv 3`. Each trial sends sixteen
72 KiB requests on one stream and verifies the inverted replies and EOF.
The proxy delays both directions by 4 ms. It checks a stable session and
endpoint from the first large packet, allowing independent Go preflight
traffic. Loss discards packets 37, 109 and 403 of at least 800 bytes
each way. After eight replies the client pauses for 2.5 seconds.
`next_request_ms` times request nine. The longest gap between large
replies identifies the quiet interval. `during_up` and `during_down`
count session packets from 550 ms into the gap until 250 ms before
its end. `first_up_ms` is relative to the last large reply before the gap.
These wire observations include other control traffic. Only the Rust
client reports a decoded PING count. Only the Rust server samples
retained symbols, at 600 and 2,200 ms from the half-transfer point.

## A long pause with one path disconnected

`python3 -B interop/bursts.py out.csv 2 rest` sends 16 sequential
1,024-byte requests on a single stream. The gap after reply eight lasts
23 seconds. The relay discards both directions on path 0 or path 1
from one second after startup, without restoring that path. Four pairs
run concurrently, each with two UDP ports and one session. The echo
endpoint inverts every byte. The test checks each reply, EOF, and at
least 8,192 bytes of traffic on the surviving path per direction after
the pause. `quiet_s` measures from the last forwarded upload on the
blocked path to the first packet of at least 400 bytes after the pause.
The `after_*` counts and byte totals use that same 400-byte threshold.
`mid_*` counts lengths 400–799 including possible split repairs. They
are length bins only. The relay cannot identify the encrypted frames.
The Rust responder must report the blocked path as stale. From the
lull batch, the Rust initiator must send at least one idle PING. The
`rust_idle_pings` count covers the whole transfer, including all 16
requests. Go has no corresponding counter in the fixture.

## Exchanging the fast directions

`python3 -B interop/lanes.py out.csv 5 flip` gives two paths a shared
capacity of 6,000,000 bytes/s per direction. Initially uploads on path
zero and downloads on path one have 2 ms of propagation. The other
directions have 14 ms. Roles switch after the first 2,800 reply packets
of at least 800 bytes, retaining FIFO order on each path. In each half
`fast_*` counts how many of the final 1,024 large packets used the
lower-delay path in that direction. The aggregate ratios give equal
weight to each trial. The helper columns count Rust client transmissions
on an alternate selected because the preferred path was blocked.

## Timed short writes

From the burst batch, `python3 interop/bursts.py out.csv` measures 16
consecutive 32 KiB requests per trial over the same stream. The client
checks inverted bytes and EOF. It pauses for 6 ms between replies and the
next request. The relay adds 4 ms per direction with a separate send
clock of 10 MB/s each way. The loss case drops the 120th, 121st and
250th packets of at least 800 bytes in each direction. The rows report
each request in ms, p50 and the maximum. Summary values are medians of
three trials, including the median of the three maxima. Learned rates
are in bytes per second. Application scheduling is part of each timing.

From the copies batch, `python3 interop/bursts.py out.csv 3 quick`
uses two paths in one session and 16 requests of 1 KiB. It drops the
4th, 7th and 13th packets of at least 800 bytes per direction in the
loss case. The four path counters count large packets before loss.
`rust_copies` comes from the Rust client and is empty for Go clients.

From the probes batch, `python3 interop/bursts.py out.csv 3 pause`
uses the same two paths. At the fourth large reply the relay stops
accepting packets on both paths in both directions for 120 ms, including
control traffic. Already queued packets can arrive. Both ports, all 16
correct responses and EOF are required. The maximum request time
includes the part of the outage experienced by the application.

## Inline datagrams

From the brief batch, `python3 interop/streams.py out.csv brief` sends four
flows of 16 distinct 512-byte datagrams in a single burst. In each direction
the relay drops the fifth and thirteenth nonzero-session packets of at
least 500 bytes. Each client reads for 1.1 seconds, verifies each inverted
payload and its flow and rejects duplicates. The per-run CSV reports the
last reply in microseconds and the actual number of replies out of 64.
The summary adds the counts from three runs per pairing. Client-side
Rust counters count packets, including repair packets and recovered
sources. A lost packet can contain several datagrams. A separate
`serial` run uses identical drops with one outstanding request per flow.
Each of 64 replies must arrive before the application deadline. Neither
fixture retries application messages.

## Mixed load

From the flight batch, `python3 interop/streams.py out.csv mixed` shares one
session between four reliable 64 KiB transfers and four UDP flows. Each
UDP flow starts sending after 8 ms, checking the previous response before
sending its next 512-byte datagram. Every run requires all 64 responses,
all 262,144 reliable bytes and all four reliable EOFs. After handshake,
the relay adds 4 ms per direction and independent 2.5 MB/s transmit
clocks. The loss case drops packets 5 and 71 of at least 800 bytes per
direction. The TCP and first UDP columns time completion of all reliable
streams and arrival of the first datagram response from the same start.
The maximum UDP column records the worst single request. CSV rows use
microseconds, summary medians use milliseconds. The clients include
socket scheduling and the fixture's local echo service in these times.

## Repair computation

`./interop/compare-recovery.sh >timing.csv` uses a 256-packet stripe with
1,390–1,400 byte members. It erases the first 1, 16, 64, 128 or 256
packets and generates one extra symbol for each case, in whole and
two-part layouts. Each implementation verifies every recovered byte.
A separate comparison checks all 1,315,310 bytes of coded payload with
`cmp`. The release timings in nanoseconds exclude the warm-up and include
five samples per pattern. Go produces a batch with NewBlock and Repairs.
Rust builds the individual repair frames used by Streams. Rebuild in Go
checks each emitted symbol in its callback. Rust assembles packets in
rebuild and compares their bytes after timing. The cost of packet I/O,
control feedback and migration is outside these measurements.
Use `./interop/compare-recovery.sh --no-default-features` for the portable
Rust path. x86-64 timings here use an AMD Ryzen 7 5800. AArch64 validation
under QEMU covers correctness only.

## Ordinary UDP under load

Run `python3 -B interop/load.py out.csv 3` after building both relays.
One hybrid session with CC and FEC sends unique 1,200-byte messages
through a relay with 4 ms propagation, 1,600,000 bytes/s service and
32 KiB queuing capacity per direction. After 50 warm-up messages at
100/s, each run offers 400 at 700/s, 1,500 at 1,500/s and another 400
at 700/s. Allow 350 ms to collect the tail of each phase, 1.5 s after
overload. The application makes no retries. Replies invert byte order.
The relay counts attempted tunnel bytes including repairs and controls,
and packets dropped at its queue. Kernel drops and pacing drops do not
show up in those queue counters. `echo_mbps` uses the longer of the
offered interval and the time to the last observed reply. Latencies
cover only replies within the collection interval. Missed messages
count against delivery, including late responses outside that interval.
Overload results are sensitive to host scheduling.

## Interactive writes during a bulk transfer

`python3 -B interop/bursts.py out.csv 3 rpc` starts four 512 KiB streams,
then a fifth after the first 64 KiB of bulk replies. The fifth sends
16 sequential 1,024-byte requests separated by 6 ms after each reply.
All streams require bytewise inverse responses and EOF. The relay gives
each direction 4 ms of propagation and 2,500,000 bytes/s of capacity.
With loss it discards every 97th packet of at least 800 bytes in each
direction. `overlap` counts short replies completed before the final bulk
byte. At least eight must overlap. The latency columns include all 16
replies, and `mbps` includes all five streams. `rust_beside` counts
reliable source packets in the separate interactive FEC class.

From the owed batch, `small_up` and `small_down` count UDP packets up
to and including 200 bytes. Wire counts include all UDP payloads seen
by the relay before losses. Maximum queue delay is the largest time a
packet admitted by the relay would wait for its direction's transmit
clock, before serialization and propagation. It excludes kernel queues.
The instrumented baseline used the quiet batch binaries and ran alongside
other local tests. The separate quiet repeat has the original latency
columns without instrumentation. Compare repeated medians, as timing varies.

## Changing the UDP ceiling during a session

`python3 -B interop/recalibrate.py out.csv` uses one hybrid session per
pair and direction. It runs the four pairs concurrently. Every 40 ms the
application sends a fresh numbered request with no retries. One direction
carries 4,132 bytes and the reverse carries 36. CC is enabled. Receiver
surveys are off so the result isolates sender length detection. The relay
drops packets above 1,452, then 1,273, then 948 and finally 1,452 bytes
on the measured direction. It rejects session changes and the application
checks each response and rejects duplicates.

Each stage requires twelve packets at the exact ceiling, twelve consecutive
fresh application replies after first reaching that ceiling, and a drop
at each downward transition. The stage deadline is 75 seconds.
`first_at_cap_ms` is the first exact-size packet, which can be a probe.
`elapsed_s` also includes the validation requests. `drops` counts all
oversize wire packets including calibration probes. Lost application
messages can occur during the transition. The two directions can have
different recheck delays because each sender uses its own loss history.

The exact-size test is stricter than the reference's eight-byte search
interval. `./interop/compare-reach.sh` runs the same 948-byte ceiling from
253 starting limits (1,200 through 1,452). The Go and Rust search steps
agreed. 205 finished at 948 bytes, 32 at 947, and 16 at 941–946. Distinct
rechecks can begin at different sizes after an outage. Compare the
`replies` and `largest_passed` columns if a stage fails. A stage below the
exact target still fails the test.

In the watch batch, the [instrumented dense runs](watch/dense-diagnostics.csv)
used only Rust peers with a trace of the size classifier. The idle variant
is the idle batch. The keep variant schedules UDP keepalives from outgoing
traffic with jitter. The held variant also allows up to 20 ms for a KEEP
report. These isolate timer changes. The normal matrix uses release
binaries without classifier logging.

## Periodic traffic during one-way UDP transfers

`python3 -B interop/heartbeat.py out.csv 3` uses a hybrid session with
CC, one port and a nominal 250 ms keepalive. After one small echo the
sender delivers 128 unique 1,200-byte messages at 32 ms intervals. The
client then asks for another echo. Each trial checks payloads, sequence
numbers, the session ID, client port and upstream socket. The four pairs
run concurrently. Upload and download trials use separate sessions.

The `small_up` and `small_down` columns count packets up to 32 bytes
during the one-way phase. These are wire lengths. A delivery report can
make a keepalive larger. `gap_up_ms` includes the start and end of the
phase, so a row with zero small packets reports the full duration. The
baseline recorded this count without requiring a short packet. Downloads
in the keep batch and later must have at least one.

## Lost size declarations

Build with `./interop/build-shape.sh` after building both pairs of relay
binaries. Run `python3 -B interop/declare.py out.csv 3` on loopback. An
ordinary handshake precedes the client's request for a 948-byte ceiling.
Drop the first or first three nonzero-SID packets from the client and
hold application traffic until 350 ms after setup. In the ride case drop
one declaration and start traffic after 12 ms. The timer measures from
the first dropped packet to the first one forwarded. Rust also asks for
a report interval in this fixture, adding eight bytes. Each client
verifies 12 replies of 4,132 bytes, each triggered by 128 bytes. Reject
a reply above the ceiling or fewer than 12 packets exactly at the cap.
The four low-volume trials in a round run on separate ports concurrently.

## Selective gaps across paths

Run `python3 -B interop/lanes.py out.csv 10 gaps`. Each path adds 1.5 ms
per direction. In both directions the relay counts packets of at least
800 bytes separately on each port. Every 137 packets it discards numbers
37 and 38 and delays number 82 by another 8 ms. It verifies all 8 MiB
of inverted replies and EOF across sixteen streams on one session.
`up0` through `down1` count packets before these losses. `held_up` and
`held_down` count delayed packets. `rust_gap_groups` counts groups
closed early by a selective report at the Rust client.

## Shared and independent service queues

Run `python3 -B interop/lanes.py out.csv 5 shared independent` to compare
two paths, both with 8 ms delay each way. The shared setup has one
4,000,000 B/s queue per direction. The independent setup gives each
path this rate separately in each direction. No packets are deliberately
lost. The test verifies 16 streams, 8 MiB and one session ID over two
source ports. Each direction's smaller share is the smaller of the two
counts of packets at least 800 bytes long divided by their sum within a
run. The measured throughput counts useful replies.

## Congestion with and without a loss-free queue

Run `python3 -B interop/lanes.py out.csv 5 clear line fifo` for two paths
sharing an 8,000,000 B/s service rate in each direction, plus 4 ms delay.
All cases use 16 reliable streams and verify every one of the 8 MiB of
complemented bytes and all stream ends. The clear case has no deliberate
drops. The line case uses separate seeded draws in each direction to
discard one in 23 packets of at least 800 bytes on average, after service.
The FIFO case instead drops arrivals that would exceed 32 KiB queued
for service. It includes short packets in the queue. Peak time includes
the serialization of the current packet. Wire bytes include drops.

The Rust client also samples the primary path's controller after each
flush. The drain and measurement columns record the first observations
in microseconds. Zero means the phase was not observed. The restart flag
records a return to startup, and -1 for line loss means the model never
published a low-rate sample. These snapshots can miss transitions within
a flush. The deterministic loss comparison checks each transition.

## Changing the reverse path limit

After the ordinary build, run `./interop/build-limits.sh`, then
`python3 -B interop/limits.py out.csv 4`. The fixture runs all four
pairings concurrently on separate loopback ports. One session and two
client sockets stay open throughout the three 1,000-request stages. The
client requests two return paths, then one, then removes the cap. It can
use both paths on the upload throughout. Each request carries a distinct
1,024-byte payload and waits for its bytewise complement. The minimum
spacing is 2 ms. We check the final 256 packets of each stage, requiring
at least 32 on each permitted path and zero on the excluded path. Time
to the last minority-path reply in the capped stage is a measurement of
data routing. It need not match the CARRY acknowledgement time.

## Loss before and after a new path opens

Run `./interop/build-limits.sh` and
`python3 -B interop/limits.py out.csv 3 overlap`. A read-only accessor in
the temporary Go build reports the primary path's whole loss estimate
and the estimate since the secondary path opened. Each client permits
one data path and requests two on return. It sends 6,000 distinct
256-byte application requests at least 2 ms apart and adds a second
socket after request 1,000. KEEP traffic provides loss samples. Drop
every second upload below 128 bytes on path 0 while the completed count
is 50–949 in the past-loss case or 1,050–5,949 in the recent-loss case.
Count 256–399 byte packets as application packets to exclude padded
probes. Verify every request and response, at least 800 alternate-path
packets and at least 350 drops. Check the last 512 uploads against
the expected path and require both sockets to carry replies.

## Opening a secondary path

Run `python3 -B interop/lanes.py out.csv 8 start start_loss`. A single
session transfers 8 MiB on sixteen streams. The proxy adds 2.5 ms
in each direction after the handshake. In start_loss it discards the
first session packet uploaded on path one. Both sockets must exchange
traffic in both directions. The test verifies every byte and EOF.
Large packets have at least 800 bytes. Each direction must carry at
least 512 across the two paths. The scheduler can use the secondary
for control alone, so the first large-packet times on that path can
be blank. `open_ms` times the first secondary upload from the first
session packet. `reply_ms` runs from this first attempt to the first
secondary reply observed at the proxy, before downstream delay.
The other timestamps are relative to the first session packet.

## Fixed interruptions and retransmission probes

Run `python3 -B interop/lanes.py out.csv 8 cut0 cut1`. In each of these
variants the proxy cuts the named path, regardless of its share. It uses
the same strict path and port mapping, 1,024 large reply threshold, 16
concurrent streams and per-direction minimum after the cut as the
ordinary cut run. Large means at least 800 bytes. Each trial must lose
traffic on the selected path and verify 8 MiB. The maximum read gap
measures a pause across the whole transfer at the client.

[Alternating revisions](repeat/old-watch.csv) compare 7190d76 (old)
and 63ff2d6 (watch) on the busier path, with 32 Rust→Rust trials each.
[Fixed paths](repeat/fixed-old-watch-first-quick-both.csv) rotate five
builds across both interruptions, eight transfers per path per build.
The first variant asks on the new port immediately, quick replies to
a KEEP at once, and both combines them. The later
[Rust→Go](repeat/fixed-Rust-Go-ready-want-want1.csv),
[Go→Rust](repeat/fixed-Go-Rust-ready-want-want1.csv) and
[Rust→Rust](repeat/fixed-Rust-Rust-ready-want-want1.csv) comparisons
alternate three builds, 16 trials per path per build. Ready is this
batch before restricting the silence timer to single paths. Want also asks for a tunnel report on the probes after a second
timeout and want1 does it from the first timeout. The variants gave
inconsistent results. The committed sender uses the original two
packets and no extra WANT. These experiments used the fixed cut
fixture with interleaved release builds. They are diagnostic samples
separate from the four-pair matrix.
