# Ordinary authenticated UDP research

The [current reference](interop/upstream.rev) is AFK-in-RL/tsubasa main.
See [current comparisons](interop/results/main/README.md). The older
Wire and incremental reports below used v314.03 (9d26211).

## Verified locally

- Rust unit and integration tests plus the separate Go core loopback test.
- DATA, FRAG, reassembly, password derivation and authenticated packet
  fixtures. Tests cover wrong keys, modified handshake responses and replay.
- Both Rust commands interoperate with their upstream counterparts under
  the [recorded loopback conditions](interop/README.md).
- The [incremental report](interop/results/wire.md) records delivery,
  path outages, link sizing and Streams with Go→Go as a control.
- The [Streams and transport comparisons](interop/results/align/README.md)
  include sustained flow handovers, independently paced paths, selective
  repairs, changing packet limits and shared or independent bottlenecks.
  The [full matrix](interop/results/align/rejoin/summary.csv) and the
  [final recheck](interop/results/align/rejoin/core.csv) list results
  by client and server implementation.

## Remaining compatibility and release work

- The client serves one local application socket and one server. It retries
  handshakes and reconnects. It compares one-way delays under mixed path
  delays. Persistent path history
  and long-running session recovery still need implementation and testing.
- The server caps active peers at 32, expires them after 120 seconds of
  inactivity and tracks up to 4096 recent handshake keys.
  Limits, overload behavior and upstream error handling need load tests.
- UDP over 1–16 paths supports phase zero and both ML-KEM modes. Fragment
  reassembly does not reorder complete datagrams. Generation FEC and extra
  repair requests run with `-fec`. Adding `-hybrid` enables sliding repairs
  when negotiated. Adaptive sizing uses source statistics and packet gaps.
  Congestion control with `-cc` implements delivery estimation and pacing.
  StreamPeer also tests a retained bandwidth estimate on a new connection.
  The recovery state machine has a synthetic comparison against the Go code.
  The delivery and path selection comparisons cover deterministic
  histories. Under load, the two implementations still differ in
  [path shares](interop/results/align/rounds/flip.csv) and
  [outage recovery times](interop/results/align/rejoin/swap.csv).
  The receiver's size survey uses control probes to confirm losses,
  distinct band and MTU searches and retries after silence. It matched 60
  synthetic reference surveys. Packet sizing matched 45,090 plans. The
  sender matched 6,144 length classifications and 1,280 bitmap updates
  against Go. A missing band can remain undetected if report intervals
  do not distinguish it from ordinary losses. Automatic triggering depends
  on the traffic and report schedule. Rust has an extra survey
  trigger for repeated, unambiguous gaps in the middle of the length
  distribution. See the [repeat trials](interop/results/align/hint/repeat.csv)
  and the [earlier timeout](interop/results/align/line/dense.csv).
  The Rust sender also has a timeout
  for a path on which long requests receive no reply.
- Hybrid Streams support byte delivery, half-close, reset, credit updates,
  stripe repairs, gap feedback and retry timers. UDP flows support in-band
  and separate packets. The Rust sender uses groups of 64 to 256
  packets and shorter tails. With delivery estimates it applies byte-window
  pacing and feedback timers. Clocked inline datagrams can be protected
  for one second using [brief stripes](interop/results/align/README.md#inline-datagrams).
  Delivery is best effort. [Same-peer session replacement](interop/results/align/README.md#migration-fixture)
  preserves stream state under load with a two-second receive grace period
  for up to eight previous sessions. A smaller replacement can carry
  queued data and half-size repairs. It still needs room for a repair of
  each outstanding stripe. If a live path shrinks below that size, large
  losses may remain unrecoverable. Multipath Streams have
  independent repair groups, pacing and reorder feedback.
  Short-write pacing matched 768
  reference decisions. Long-running tests on physically distinct networks
  are still outstanding.
  The embedding application must implement target policy and connections.
  Chimera Client and Server have not been linked or deployed.
- The commands accept explicit IP endpoints. Full
  configuration compatibility, TUN, cross-platform testing and real
  network performance have not been validated.
- Independent security and license review remain outstanding. No external
  deployment or production use has been validated.
