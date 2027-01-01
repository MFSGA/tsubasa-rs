# Wire v2 transport and Streams

The Rust `tsubasa-client` and `tsubasa-server` binaries implement a subset
of ordinary authenticated Wire v2 UDP on explicitly configured IP sockets. They exchange DATA
and FRAG packets with the corresponding unmodified Go binaries. The server
keeps a separate upstream socket per session. The client retries handshakes
and reconnects after silence. Append `-fec` to both commands for generation
FEC with adaptive repair requests, and `-cc` for optional pacing. Append
`-pq` to each Rust command to require the ML-KEM-768 key upgrade. Go
already advertises this capability. Use `-hybrid` instead of
`-pq` to carry ML-KEM pieces in the handshake. Combine it with `-fec`
for sliding repairs when negotiated. Starting with its first protected
packet, each sender requests delivery reports at 20 ms intervals even
with pacing disabled. Each bitmap covers at most 128 recent packets.
The peer can defer a report when traffic is sparse.

Add `-paths 2` on the client
to open two UDP paths in one session. Short headers, compact feedback and
compact data frames are negotiated. The hybrid client remembers paths where
thirds can be used for a later handshake. The client enables automatic
calibration by default. Short-header sessions watch delivery reports for
missing length ranges. A healthy path needs no initial sweep. Use
`-calibrate=false` to disable the reverse survey or `-mtu N` on either
end for a UDP payload ceiling of 508–2048 bytes (default 1452). Reactive
size probes can still run after apparent loss of large packets.
For a manual interval use `-window 421-564` on both commands with
`-calibrate=false` on the client. This option takes IPv4 total lengths.
The library takes UDP payload lengths, here 393–536. `Session::configure_profile`
and the blocking adapters' `run_with_window` apply this setting. When a size
in that interval would be sent, a length-bearing frame can be padded to
537 bytes. A window extending through the ceiling lowers the usable limit.
`Session::next_send` includes outgoing and reverse probes, retries and
declarations. For a reverse survey on demand, enable calibration in
`Session::configure_link` or `configure_profile`, then call
`Session::request_calibration`. Continue driving `flush` on its deadlines.
A size or report-period change can ride on traffic until its version is
confirmed. The first standalone send is due after 5 ms. Subsequent retries
start at twice the declaration RTT (20 ms minimum), falling back to the
handshake RTT. `Session::declaration_rtt()` returns only samples confirmed
on the first attempt. A late confirmation cannot cancel a newer version.
Inspect the per-path `passed`, `drops` and `max_wire` fields in
`Session::paths` separately from the negotiated `wire_limit()`. A tentative
ceiling on a spare path does not restrict the active paths. A replacement
starts with the old path's smaller ceiling and rechecks it. Only a
single path can trigger a size sweep from silence alone. On multiple
paths a sweep needs evidence from packet lengths or a socket error.
An inactive path forgets a provisional limit and keeps confirmed ones.

On short headers Rust can also request a size survey when repeated
reports lose a group of at least four identical intermediate sizes.
Packet counts and byte totals must rule out a mixture of shorter and
longer losses. The evidence must pass the usual three-report and
probability thresholds, with 15 seconds between additional requests.
This extra trigger can make survey timing differ from Go. The active
survey still has to confirm the range before the profile changes.

See the [test matrix](../interop/README.md)
and [remaining gaps](../PRODUCTION-READINESS.md) before interpreting the results.

The [incremental comparison](../interop/results/wire.md) includes Go→Go,
Rust→Go, Go→Rust and Rust→Rust. It records RTT, goodput, delivery,
recovery after a path outage, link sizing and Streams. The
[earlier baseline](../interop/results/README.md) predates compact frames.

## Embedding

Use the public `session` module to drive an authenticated connection from
your own socket loop, or run `relay::Client` and `relay::Server` on worker
threads. Their `run` methods take an already bound UDP socket, a derived
32-byte PSK and an atomic shutdown flag. The CLI is an adapter. Endpoints
accept IPv4 and bracketed IPv6 literals. Choose a trusted application
listener address since the first application socket selects the client peer.
The wire listener requires authentication. Exposure and firewall policy
are the caller's responsibility. See [incremental results](../interop/results/wire.md).

The built-in socket loops forward ordinary DATA directly from the
authenticated receive buffer before reading the next packet. Fragment
reassembly and FEC recovery keep their own storage. A direct packet can
also complete older repairs, which follow it in delivery order.
`Session::receive` and `Session::receive_from` still return owned bytes
and leave the caller's input unchanged. After a successful write, each
session can retain one ciphertext buffer of at most 2 KiB for reuse.

## Streams

The library exposes reliable byte streams. Use `HybridCache::dial_streams`
on the client and `HybridResponder::with_streams` on the server. Keep one
`streams::Connection` per authenticated client and token. Its event loop
delivers targets to the embedding application's routing policy. No target
is dialed automatically. A target received over the network needs the same
authorization checks as any other proxy request.

Use `Connection::open_last` for background transfers. A peer with CapLast
also schedules that stream behind ordinary traffic on the return path.
When driving a raw connection, call `Session::update_stream` first.
`StreamPeer` applies negotiated capabilities during setup and migration.

For negotiated LINE reports, `Session::peer_line()` returns the last
downlink estimate, including aggregate capacity when present. Call
`HybridCache::observe` before replacing a client session. A cache belongs
to one authenticated service. It retains the highest rate for a single
local and remote IP pair for up to a day. The responder treats this as a
startup hint subject to congestion feedback.

To carry UDP flows too, use `HybridCache::dial_datagrams` and
`HybridResponder::with_stream_datagrams`. Opt into separate packets only
when the socket loop handles both session DATA and STREAM frames.
After `Connection::open_udp`, check `Session::separate_datagrams`.

- If enabled, use `Session::send_stream_datagram` with the next session
  sequence number. As in Go, these messages use the selected packet
  route immediately. The Streams pacer still controls reliable stream
  traffic. To rate-control UDP too, negotiate inline datagrams on the
  sending end (`cc: true` in a profile). Route received DATA by peer and
  `streams::datagram_token` to `Connection::receive_datagram_packet`.
- Otherwise use `Connection::send_datagram` and drain `poll_transmit`
  as for byte streams. `send_datagram_at` uses a host-supplied timestamp.
  The queue keeps the most recent 64 datagrams across all flows and drops
  entries older than 50 ms. A datagram needs 64 bytes of framing headroom.

A clocked Streams connection that negotiates the short format protects
in-band datagrams with separate FEC groups. Consecutive packets can
share a group for up to 8 ms. Repairs account for consecutive losses
reported by the receiver. The sender can issue fresh repair symbols for
up to one second and never replays the raw datagram. Short-format support
and a delivery budget come from `update_stream` or `flush_stream` with CC
enabled. Check `coding_stats()` for source packets, groups, repairs, queue
drops, size drops and packets unconfirmed at expiry. A packet can carry
multiple datagrams.

Both deliver `Event::Datagram`. The application should expect UDP loss
and reordering. OPEN and FIN still use reliable delivery. Keep reading
the socket and polling timers while a write is waiting for credit.

[The local example](../examples/streams.rs) exercises four streams and
half-close over UDP. Use fresh PSKs from the host application's configuration
for integration. The example uses fixed test material and loopback sockets.
The ordinary UDP commands do not advertise the Streams service.

## Driving Streams from a socket loop

Enable the per-path delivery estimator with `session.enable_cc()`. Pass
incoming payloads to `Connection::receive_at`, then call
`session.update_stream(&mut connection)?` and drain `poll_transmit`.
Repeat when either `Session::next_send` or `Connection::next_send` is due.
Keep polling after the application consumes a FIN so the peer gets its
last acknowledgement. The connection's `coding_stats` reports source and
repair counts, the largest closed group and whole-packet repair use.
With Cap312, a final full-sized byte segment can use LAST and a
standalone repair can use LREPAIR. The encoder accounts for ACK space,
the actual watermark and the negotiated token header before emitting
a packet. Check `stream_payload_limit_for(token)` when providing your
own send loop. `compact_sources` and `compact_repairs` count these
encodings. Neither the report prefix nor tunnel padding enters FEC.
With `Session::flush_stream`, the sender also reserves space for
outstanding path reports before framing data. It prefers the sending
path when only some reports fit. Feedback shares the wire budget and
stays outside the numbered payload tracked by Streams.

A completed reliable stripe triggers three reports. The clocked receiver
uses observed loss to decide how many times to repeat a final report
(up to 16), falling back to the incoming loss estimate on an unmeasured
path. The gap is one sixteenth of an RTT, clamped to 2–20 ms. A fresh
arrival cancels ordinary repeats. A repeated TALLY can include the last
set of path delivery counters even when no new packets arrived. Use
`CodingStats::repeated_reports` to count reports with no fresh arrivals.

Every numbered packet, including a timeout PING, identifies the earliest
stripe that may still need repairs. Once all stripes settle, an initiator
waits 1–2 seconds and sends a final PING if its last member is at least
32 packet numbers past the last confirmed watermark. This also runs
with periodic keepalives disabled. Check `CodingStats::watermark_pings`
and `Connection::retained_fec()` for the effect on the receiver. The
latter walks the live stripes and sums stored source and repair bytes.
It excludes allocation overhead and application queues.

A single TALLY can close several open groups early. Each group compares
its confirmed source count with the members beyond the reorder window
of its sending path. A truncated report leaves unmentioned later groups
alone. Repairs already in flight delay further work when they still have
a reasonable chance of covering the gap. Once enough symbols arrive,
the sender waits for outstanding sources and repairs before sending one
extra equation. `CodingStats::gap_groups` counts early closures.

Until a path reports its own loss, repair sizing uses settled incoming
packet gaps from this connection. The first forward sample, including
one with zero loss, supersedes that estimate. A group that is still
waiting for feedback uses the latest loss estimate of its source path
even if the repair goes out on another one. A reverse estimate alone
cannot activate whole-packet repairs.

A pacing delay keeps the current FEC group open. A full congestion
window starts a separate timer for the affected path, normally 2 ms.
If the application runs out of work, the sender protects all unconfirmed
closed groups on the stopped paths, even at an exact group boundary.
It checks the remaining repair budget once more after the first pass.
Repairs already received or in flight count toward that budget.

`Connection::unsettled_bytes()` tracks the contiguous sequence of
numbered payloads still awaiting Streams feedback across all paths.
Tunnel delivery updates release capacity on their own path independently.
`datagram_flight()` estimates current wire bytes charged to brief stripes,
including outstanding repairs. The sender gives this traffic its own
single window even during a large byte transfer. It can send early if
the next scheduled send is less than 8 ms away.

Probe timers run from the last numbered transmission. Active paths with
outstanding data can extend the timeout using their smoothed RTT and
variation. Forward progress resets the backoff without restarting that
clock. Two packets can bypass a full window at timeout. Additional repair
symbols depend on the observed loss and whether the packet was split.
Rust deliberately spreads that pair across two eligible measured paths
when possible. Go can choose the same path twice. The first probe uses
the estimated arrival time and the second avoids that first path when a
current alternative exists. A stale path cannot serve as the alternate.

On x86-64 and AArch64 the default `fast-aead` feature uses `ring` to
authenticate ordinary packets with AES-256-GCM. Building it requires a
target C compiler. The Nix shell includes one for the host. Other targets
and builds without this feature use RustCrypto. Both keep the wire header
as authenticated data, check the full tag and update replay state only
after verification. Each active receive path allocates a 1 KiB bitmap
covering the most recent 8,128 counters.

The default `fast-fec` feature uses safe vector operations from `pulp`
on x86-64-v3 and AArch64 NEON. All other CPUs use scalar arithmetic.
On x86-64-v3, a closed Streams group can combine 48 or more symbols
for at least 16 pending repairs at a time. It caches at most 64 repair
bodies across sends. Each send still selects the path and packet number
and writes a fresh header. Switching to halves invalidates the cache.
For 64 or more missing symbols the receiver factors the coefficient
matrix separately, applies the rows in blocks and checks extra repairs
for consistency. Smaller gaps use the existing direct solver.
Embedders can set `default-features = false` and enable either accelerator
independently, alongside `transport` or `profiles` as needed.
Run `./interop/compare-recovery.sh` in the interop shell to check coded
bytes against Go and time recovery of up to 256 lost packets.

Streams learn a sending rate for short bursts from up to 16 completed
samples on each path. Growth, losses and extra forward queueing affect
the next burst. Use `Connection::burst_estimate(path)` to inspect the
rate and probe interval. Sustained transfers follow congestion control.

A measured handshake supplies an initial round trip for pacing and
recovery. Inspect it with `Session::handshake_rtt`. The first delivery
report replaces the estimate and starts the minimum. Later reports
smooth RTT and variation and update relative one-way delay on the
same clock as the path selector.

For measured paths, inspect `PathMetrics::application_limited` and
`pacing_margin` to distinguish periods with insufficient work from
pacing waits. A Streams sender measures the time blocked until its
next numbered packet. Sending an ACK alone does not end that wait.
Ordinary UDP uses recent pacing holds and the forward queue estimate.
With CC it shares one byte budget across the active paths, including
the cost of framing, fragments and synchronous repairs. The relay leaves
new datagrams on the application socket when one is waiting for credit
and requests larger socket buffers. Embedded sessions can enqueue up to
256 ordinary writes and use `next_send` and `flush` to service them.
A single pacing delay above 50 ms or a full queue drops the write.
`Session::datagram_stats()` reports pending, emitted and dropped writes,
plus payload and wire byte totals. This covers paced UDP only.

With sliding repairs, the sender estimates loss separately on transmissions
that follow a longer gap. When they see significantly fewer drops, their
loss rate sets the repair budget. Four consecutive forward queue estimates
over 3 ms also suppress the extra repair floor on large groups. The budget
uses only active paths and skips the MTU probe sequence. The sender adjusts
how many older sources enter a repair as traffic and coding costs grow.

A host that owns its own delivery estimator can call `set_send_budget`.
Without an estimator, standalone connections use immediate reports, a
32-packet flight limit and timer-based packet retries.

For a dedicated token, `session::StreamPeer<K>` keeps that connection
across handshakes. Pass a stable service identity on the initiator and
the authenticated user identity on the responder. The host negotiates a
fresh session, waits for the authenticated move notification on the
responder, then calls `replace`. A peer address or stream token alone
cannot identify a user. A replacement must support the same datagram mode.
The connection follows the session's measured payload limit, subject to
any explicit `set_packet_limit` cap. `packet_limit()` reports the current
budget. A narrower path splits queued bytes without charging flow credit
again. Already numbered packets keep their stripe membership and can be
recovered with two shorter symbols. Replacement fails before switching
if the negotiated ceiling and configured window cannot carry even those
repairs. A provisional path limit after a switch restricts new data without
invalidating repairs for the predecessor's packets. An oversized queued
in-band datagram is dropped and counted by `coding_stats()`.

A replacement may receive data while the host waits for the move
notification. The initiator sends a versioned PLACE proof immediately.
While awaiting confirmation it reserves space alongside new stream data
and retries on the declaration timer. Further reminders at 150 and 600 ms
use the immediate predecessor, even when several retired sessions can
still deliver data. The host must drive `flush` on the new socket throughout
the transition. Use `Session::set_stream_queue_limit` to bound pending
Streams payloads per session (2,048 bytes to 32 MiB, default 32 MiB).
There is also a 262,144-packet cap. Lowering the limit preserves existing
entries. Excess arrivals count as dropped and reliable data can be
recovered. Use `Session::stream_queue_stats` to track peak and current
occupancy and cumulative drops. Budget memory across all pending sessions.

Keep receiving on previous sockets while `accepts` is true. Call `flush`
on the current socket and schedule `next_send` even when no application
writes are pending. [The migration example](../examples/migrate.rs) uses
one dedicated connection with sixteen concurrent streams and switches
its UDP socket twice. If the host knows the entire old path has failed,
use `replace_after_outage` instead of `replace`. After validating the
successor, it schedules replacement symbols for outstanding work on
the failed paths. Normal handovers allow the old packets time to arrive.
Within a session the scheduler handles departed paths automatically.

Each path keeps up to 2,048 recent sends for delivery and RTT reports.
Every packet retains its own number, send time, size and cumulative
counters. Consecutive or alternating traffic classes can share identical
delivery clocks. A late report still uses the original clock, even after
a newer packet has been acknowledged. An idle keepalive after more than
five seconds releases both the send history and its clock storage.

When a previously measured path returns from an outage, the first
fresh report starts a new interval. Delivery counters release the
acknowledged flight and leave later sends outstanding. The controller
ages its loss samples across the gap and skips the missing interval
when classifying lengths or pricing repairs. If the outage interrupted
a rate trial on a replacement session, the sender retreats to half
of its current bandwidth estimate.

A replacement takes the largest delivery estimate from the previous
session. It uses the handshake RTT until a report arrives. With more than
32 packets queued it tries three quarters of the remembered bandwidth. This is 46,464 bytes at
the default 1,452-byte ceiling or 30,336 at 948 bytes. A different RTT or an unhelpful
lower bound skips the trial. The sender counts only bytes sent in the
trial round when deciding to resume or retreat. If queuing increases
and the receiver clock shows a lower sustained rate, the trial ends early. Use `Session::paths` to
inspect each path's `resume` status, delivery rate in bytes per second and
congestion window in bytes. `PathMetrics::mss` is the UDP ceiling used
by congestion control and stripe sizing. It follows the active paths and
the peer size declaration. A temporary padding exclusion or FEC reserve
only reduces the packet payload. Refreshing the stream estimate mutates the
session because the controller needs the connection's current backlog.

### Peak and sustained delivery

`PathMetrics::bandwidth` is the peak delivery rate over ten bandwidth
rounds. `PathMetrics::sustained_bandwidth` estimates how much remains
after a burst. Both are in bytes per second. During continuous traffic,
rounds of at least 32 packets can reveal a limiter. A fall in delivery
then limits compensation for loss. Two rounds substantially above the
sustained estimate clear the limit. Idle time is excluded.

### Startup and loss below capacity

`PathMetrics::phase` exposes `CongestionPhase` when the controller is
enabled. If a startup ends with loss and no clear queue growth, the
sender lets its queue drain. It then measures loss below the estimated
capacity, initially at 0.75 of that rate. After at least 32 packets'
worth of feedback it compares that sample to the last two startup
rounds. A significant loss excess during startup can establish a rate
ceiling. Similar loss at both rates can restart growth. `line_loss`
reports the current below-capacity estimate, including any seed from
a successful handover. The loss allowance stops when steady traffic
loses substantially more than that baseline.

During a short write, consecutive packets less than two packet times
apart at the current pacing rate can still fill the link. They do not
contribute to the below-capacity estimate while bytes are in flight.
A control packet between them leaves the payload clock untouched.
A paused probe contributes no samples to the per-gain loss buckets.

### Bandwidth probes

When a rate probe ends, the controller sets the drain gain and its
duration together. Both stay fixed while delayed feedback determines
the next gain. A pause for a multipath trial restarts the phase clock.
`PathMetrics::sought` gives the start time of a full probe that failed
to increase the delivery rate. A growing, suppressed or application-
limited probe provides no such evidence. Before opening a trial for a
long write, Streams waits for a result from that write or an established
`bandwidth_ceiling` (bytes per second).

## Path selection

Call `Session::add_path` with a connected socket per extra path. The
first `flush` sends a KEEP asking for counters on each new local socket,
even when the application is idle. Keep reading every socket. The path ID
is authenticated on the wire. The responder associates a new address only with newer packets. With
`limit_paths(n)`, up to `n` measured paths can carry traffic while the
remaining sockets take part in probes. Zero removes the cap. Check
`paths()` for the active set and the more stable `steady` choice.
`Session::request_peer_path_limit(n)` lets an initiator request a separate
return path limit on one server port. The responder applies the smaller
nonzero cap. Use zero to clear a request. `path_limit()` exposes the local
effective limit. `confirmed_peer_path_limit()` tracks acknowledgement of
the latest request. Actual traffic can take another evaluation interval
(250 ms) to move. `StreamPeer` forwards `add_path`, `limit_paths` and
`request_peer_path_limit`. A replacement session inherits the limits
unless the caller configured its own. Add its sockets separately.
The [two-socket client](../examples/limits.rs) shows how to change limits
while receiving packets on both sockets.

The path selector compares one-way arrival times within the session,
so an asymmetric route can use different paths in either direction.
`PathMetrics::loss` includes the traffic probing for extra bandwidth.
`own_loss` and `own_samples` exclude those probes for route selection.
The counts decay with a 15-second time constant.
`Session::path_loss_since(path, other)` returns an estimate covering the
time since the other local path was added or its peer address changed.
When comparing two paths for a switch the selector uses their shared
period, so old losses cannot give a new path an unfair advantage. Joins
still use the whole history. A later delivery report
can fill a gap without adding another RTT sample. FEC still counts
missing packets in its own packet-based window.

The route monitor estimates the reverse direction from incoming
counters. Inspect `incoming_loss` and `incoming_samples` alongside
`loss`, `unanswered` and the cumulative `questions` count. A series of
missed reports uses both directions to set a retry threshold. The delay
is measured from the latest request. Traffic on other paths can trigger
short samples without requesting immediate delivery reports.

A KEEP with an explicit WANT requests an immediate reply. A periodic
sample without WANT can leave a report pending for up to 20 ms. Traffic can
carry it earlier, with preference given to the outgoing path. A full
payload or an excluded size band can leave the report pending. Call
`Session::flush` when `next_send` comes due even on an otherwise idle link.

For multiple Streams paths, enable CC, call `Session::flush` and
`Session::answer`, then `Session::flush_stream`. That method chooses the
path before producing each packet and drains at most 64 per call. Each
path has its own outstanding byte count, pacing clock and open repair
group. Pass the token, path and payload from `take_stream_packet_on` to
the appropriate connection's `receive_on`. With `StreamPeer` the
corresponding calls are `flush` and `receive`. Single-path applications
can keep using `update_stream` and `poll_transmit`.

Streams builds each frame directly in its outgoing packet buffer. The
space reserved for the outer header stays outside the padding and
feedback calculations. The sender assigns a packet number after any
preceding probe and authenticates the completed frame in place. A queued
packet keeps the ciphertext, flags and probe status. This saves one full
frame copy and lets the socket loop account for partial writes without
holding a second copy of each payload.

On Linux, a single-path Streams sender groups ready datagrams without
waiting. It uses UDP segmentation for runs of equal-sized packets with
an optional short tail. Each packet must be at least 1,000 bytes. A run
holds at most 64 packets and 65,000 bytes. Each packet keeps its own
counter and authentication tag. The client tries a run with a delivery
probe and waits for a positive report before using it regularly. Three
reports showing no arrivals disable segmentation for that path.

For other lengths or when segmentation fails, `sendmmsg` submits
individual datagrams. A partial write consumes only the accepted prefix.
The remaining packets keep individual MTU error handling. Other platforms
and multipath sessions use individual writes. On Linux, the Tokio receiver
can use UDP GRO. It splits a group using the kernel-provided segment size
before authenticating each packet and discards truncated reads.

The receiver samples arrival before decoding. To decide when to defer an acknowledgement, it compares
the smoothed outbound delay above the recent minimum with one quarter
of the smoothed RTT. See the [Linux measurements](../interop/results/main/README.md#linux-streams-batching).

For a connected UDP initiator, schedule `Session::keep_open` after the
first keepalive interval and follow `KeepOpen::again` thereafter.
`sent_on` records the path used, if any. The call checks the last outgoing
traffic on paths that recently carried incoming data. With compact
headers, the most recently used path wins unless another measured route
has a minimum RTT more than 5 ms lower. A continuous download can
therefore still trigger keepalives. `Session::probe` sends immediately.

The blocking UDP client handles this automatically. An interval of zero
disables periodic checks. For other settings the client varies the
interval by up to 30 percent. An incoming packet cancels missed-probe
retries. If uploads continue without any answers, the client probes the
peer before reconnecting.

After two seconds of rest a responder rechecks which paths still have
recent arrivals. A path is stale if its highest counter has not advanced
for more than 20 seconds and another path advanced more than two seconds
later. Read `PathMetrics::stale` for the current assessment. The sender
keeps at least one candidate and avoids copying short writes onto a stale
path. Traffic on the path makes it eligible again.

A clocked initiator with open streams and no outstanding packets sends
an idle PING after 35–50 seconds. Responders have no periodic timer by
default. Use `Connection::set_keepalive(Some(interval))` to set a fixed
period, or pass `None` to disable it. A request awaiting a reply can
still trigger a PING after four probe timeouts. An apparently unfinished
large reply starts this check after one timeout. The delay doubles until
it would exceed two seconds. New work takes priority over the PING.
`CodingStats::idle_pings` counts the numbered packets sent by both timers.

A trial compares delivery with and without extra capacity from one
candidate. It alternates across sixteen intervals as long as the slowest
participating minimum RTT, at least 20 ms each. Each path accounts for
its own delivery clock and unconfirmed packets. The result combines
only complete pairs of intervals from all participants.

When the preferred path is paced or has a full send window, a helper
path can take bytes from a busy stream. Short responses and feedback can
then wait for the preferred path. The sender also accounts for repairs
sent on a helper. Inspect `CodingStats::helper_sources` and
`CodingStats::helper_repairs` to see how often this happens.

For concurrent reliable streams, a stream sending less than half the
recent maximum can have its replies protected separately on Cap312.
The budget begins at one bandwidth-delay product. Incoming data resets
it, and it replenishes gradually between replies. These groups use split
repairs. They close after two milliseconds of quiet. While the same
class of data is waiting on the send clock, they can span an eighth of
a round trip or the time to pace 16 packets, whichever is longer.
Data remains reliable across a long pause. Inspect the
`interactive_sources`, `interactive_groups` and `interactive_repairs`
fields of `Connection::coding_stats()`.

For short reliable writes with multiple usable paths, the sender also
samples stale alternatives. It can copy the write onto a current alternate
when the expected time saved by avoiding a retry covers the extra send
time. The copies use the same packet number and FEC member. The receiver
delivers once and can report arrivals on both paths. The sender counts
extra transmissions in `CodingStats::copies`.

The relay and examples request 8 MiB send and receive buffers. System
limits can reduce the actual sizes. For sockets created by an embedding
application, opt in with `relay::tune_buffers(&socket)` on each wire
socket. The low-level session API preserves the host's choices.
In `flush_stream`, controls remain eligible for RTT reports, but only data
and repairs use the path's byte window. An ACK received over another path
can advance the stream without releasing that window. The session frees
bytes from the tunnel delivery counters of the path that carried them.
The sender negotiates a 20 ms reporting interval for measured packet
traffic and 250 ms for path selection and Streams. Streams also attach
delivery counters to their own reports. A declaration can use space in
a data packet if the size profile allows it. Otherwise a standalone
declaration is due after 5 ms. Hosts should call both `Session::answer`
and `Session::flush` even when the application is waiting for a reply.

A sender that has sent enough traffic for a periodic report schedules an
explicit question when that report is late. The per-path timer allows
one report period plus the greater of 20 ms and the smoothed RTT plus
four RTT variations. A fresh delivery report cancels it. This also drives
MTU recovery when the large data packets that normally elicit counters
are being dropped. Include `Session::next_send` in the host's timer loop.
