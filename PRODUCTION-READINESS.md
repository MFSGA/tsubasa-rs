# Ordinary authenticated UDP research

The [current reference](interop/upstream.rev) is [Go main at c3939fd](https://github.com/AFK-in-RL/tsubasa/commit/c3939fd228dc0a5829086b379cc5e8ffddf6b4f8),
after 314.72. Each [comparison](interop/results/main/README.md) keeps
the revision used for that run. The older Wire and incremental reports below used
v314.03 (9d26211).

The Go reference includes changes to per-packet allocations and congestion
feedback since 314.72. Use matching Go client and server revisions when
measuring throughput and latency. The Rust pacer tests cover overtaken
reports during rate recovery and a genuine increase in queueing delay. The
loopback checks do not establish parity with the new path replacement
policy, shared uplink limit or congestion controller under competing
traffic.

## Verified on loopback

- Rust unit and integration tests plus the separate Go core loopback test.
- DATA, FRAG, reassembly, password derivation and authenticated packet
  fixtures. Tests cover wrong keys, modified handshake responses and replay.
- Both Rust commands interoperate with their upstream counterparts under
  the [recorded loopback conditions](interop/README.md).
- The [v0.2.0 UDP release](https://github.com/MFSGA/tsubasa-rs/releases/tag/v0.2.0)
  passed [native relay checks](https://github.com/MFSGA/tsubasa-rs/actions/runs/53050486787)
  on Linux x86-64 and ARM64, Windows x86-64 and macOS ARM64. Each hosted
  runner checked seven packet sizes.
- The [Chimera integration](docs/chimera.md) is enabled by default in the
  linked client CLI and opt-in on the server integration branch.
  The [application tests](interop/results/main/streams-udp/README.md)
  exercised TCP and UDP with Go, Rust, Mihomo and both Chimera binaries
  on Linux. The examples also passed on isolated IPv4 and IPv6 loopback.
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
  The Chimera adapters support a [subset of Mihomo fields](docs/profiles.md).
  The integration has not been deployed or validated across host platforms.
- The commands accept explicit IP endpoints. Other operating systems
  still need coverage beyond the platform smoke tests. WAN performance
  and full configuration compatibility remain unverified. TUN is out of scope.
- Independent security and license review remain outstanding. No external
  deployment or production use has been validated.
