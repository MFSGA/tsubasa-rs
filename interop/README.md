# Binary interoperability on NixOS x86_64

Run from the Rust repository root. Skip the clone if the checkout exists.
Set `TSUBASA_REF` to select another checkout of the same revision.

```sh
git clone --no-checkout https://github.com/AFK-in-RL/tsubasa.git ../tsubasa
git -C ../tsubasa switch --detach "$(cat interop/upstream.rev)"
nix develop .#interop -c ./interop/check.sh
```

Run `nix develop .#interop -c ./interop/batch.sh my-run core` for the
[current four-pair matrix](results/main/README.md). Use a fresh run name
each time. Omit `core` to include calibration, path cuts and interactive
tests. All comparison scripts read [one pin](upstream.rev).

The script checks the revision, exports the committed tree into a temporary
directory, verifies Go modules, runs the Go crypto and frame tests, and
builds both upstream commands before adding any oracle. It runs all three
oracles and the binary comparisons. First use needs network access for
dependencies. Test traffic defaults to IPv4 loopback. For matrix.py and measure.py, TSUBASA_TEST_HOST selects another local IPv4 address. The Go server runs
with `-firewall=false`.

## Earlier v314.03 results

| Client | Server | Go client calibration | Payloads | Two clients and restart |
|---|---|---|---|---|
| Go | Go | off and default | 12/12 each | pass |
| Rust | Go | n/a | 12/12 | pass |
| Go | Rust | off and default | 12/12 each | pass |
| Rust | Rust | n/a | 12/12 | pass |

Rust 1.101.0 release builds and Go 1.27.5, upstream v314.03.
Each row uses 1, 20, 512, 1199, 1200, 1201, 1452, 4096, 8192, 16384,
32768 and 65507 bytes. The harness checks every request byte and sends a
distinct response of equal length. A second client joins twice on fresh
ports while the first remains active. Replies are sent in reverse order
to check session isolation. Passing with calibration enabled demonstrates
application delivery only. It does not establish calibration parity,
recovery after server restart, throughput, or loss tolerance.

## Quantitative comparison

The [measurement report](results/README.md) includes the Go→Go reference,
both cross-language directions and Rust→Rust. Run the entire comparison
after `check.sh` finishes, with no other benchmarks running.

```sh
nix develop .#interop -c python3 -B interop/benchmark.py
nix develop .#interop -c python3 -B interop/benchmark.py --summarize
```

The first command measures six configurations with three repetitions
per pairing. The second regenerates the CSV files from an existing
complete run. The default directory is `target/comparison`.
The JSON includes the exact executable arguments and per-ping times.
Passwords are generated in memory and excluded from the record.

## Earlier offline Go reference checks


Reference: AFK-in-RL/tsubasa v314.03, exact commit
9d262116bb47a0c2b657286ba4baf90e4cadc79c. The upstream code remains subject
to PolyForm Noncommercial 1.0.0 and its Required Notice. No upstream
source is bundled here. The two oracle programs are independent test drivers.

Use a local, authorized, unmodified checkout of that reference commit and
Go 1.27.5. Put each driver in a separate temporary subdirectory in the
reference module and run it offline (GOPROXY=off); it uses the ordinary
internal/frame package only. No proxy or listener is started.

Observed results on macOS arm64:
GO_DATA=01000301020304616263
GO_FRAG=02000100000009000200050003030405
GO_PARSE_RUST_FIXTURES_OK
GO_REASSEMBLY_MATCHES_RUST_INPUTS

Rust: cargo test --offline (24 passed), cargo clippy --offline --all-targets
-- -D warnings passed. The upstream synthetic Argon2id vector also matches.
These are source-level ordinary frame/reassembly and KDF compatibility
checks, not complete protocol or end-to-end session interoperability.

## Ordinary authenticated client-core loopback verification

The extra oracle uses the pinned upstream crypto and frame packages.
Build it in a standalone temporary cmd directory of the reference module
with Go 1.27.5. It accepts only a numeric port on 127.0.0.1. The Rust
integration test creates one temporary loopback socket, performs the
ordinary version-2 test handshake, authenticates a fixed synthetic
datagram, sends the same application bytes back, and shuts down.

Observed on the Mac:
OFFICIAL_GO_CLIENT_CORE_LOOPBACK_ECHO_OK
1 integration test passed (0.83s); 24 normal tests passed; Clippy passed.

This is a controlled one-shot echo test, not the official client executable
as a fully functional proxy and not a deployable server. It exercises no
traffic disguise, multipath, third-party forwarding, or network policy changes.

## Session lifecycle

The check script also runs `interop/lifecycle.py`. With a 250 ms client
keepalive it delays server startup, checks the upstream source port after
two seconds idle, restarts the server and checks a fresh reply from the
same client process. Rust servers use a one-second idle limit in this test.
The test retries application requests during outages. UDP messages sent
during an outage are not guaranteed delivery.

For ordinary handshakes the Rust client retries after 250 ms, doubling the wait
within a five-second attempt window. It keeps the application socket across
attempts. During that window it accepts a valid reply to any outstanding
greeting. The server looks up the session ID and authenticates each datagram before learning the peer address.
It uses a fixed three unanswered probes for silence detection instead of
the upstream adaptive path estimate. Authenticated session-end notices
also trigger reconnect. The client accepts `-keepalive 15s` (0 disables
probing) and the server accepts `-idle 120s`. Both also accept milliseconds.

## Generation FEC and loss

For generation mode, append `-fec` to both commands without `-hybrid` on Rust.
The Wire v2 codec sends each
DATA or FRAG immediately. The usual limits are 16 sources and 25 ms.
A gap estimate shortens the deadline on quiet streams. Up to 64 KiB/s
of small datagrams can close their own group, with an extra repair held
for 25 ms. Groups of up to four sources initially get at least three
repairs until the first explicit peer request. The receiver retains a
16-generation window and accepts up to 128 sources and 2048-byte symbols.
These local limits differ from upstream.

`interop/loss.py` pumps the handshake through a loopback UDP relay, warms
up the session, then drops the first packet over 900 bytes in each direction
during an 8192-byte exchange. The test expects exactly one byte-identical
request and one reversed response. With FEC off, the Rust control must
lose the fragmented request. The relay never decrypts packets.

## Additional repairs

In generation mode the Rust endpoint announces support for repair requests
and acknowledges the peer's declaration. After a repair supplies the source
count, an incomplete generation can request additional equations from a
peer advertising HARQ. The receiver waits 50 ms for late packets, sends a
second copy after 20 ms and allows three attempts 60 ms apart after each
pair. Requests expire after 400 ms. The sender retains at most 16 groups
for up to 800 ms, ignores duplicate attempts and caps extra repairs at a
burst of 256, replenished by one per two sources. Unlike upstream, the
wait is fixed and entirely unseen generations are not requested.

The loss script repeats each FEC pairing with two large packets dropped
per direction. A unit test checks the request bytes, negotiation, duplicate
suppression, fresh repair seed and expiry separately. Encrypted packet
counts alone cannot identify which repair mechanism the Go side used.

## Delayed handshake replies

In each of the four binary pairings the relay holds the first server
reply (including all its parts) until it sees two distinct client greetings
and another reply.
It delivers the first reply and discards the second. A warmup request
and its reversed response must cross the resulting session. This covers
the race where an earlier handshake succeeds after the next retry starts.

## Adaptive redundancy

The receiver counts original sources separately from reconstructed ones.
A rebuilt group allows 200 ms for delayed originals unless the group
leaves the bounded receive window first. Groups missing their repair are
charged at the estimated size on eviction. Counts are halved above 4096
symbols. Sizing uses the ratio of the second and first moving moments
of k, with weight 1/64, a one-sided Wilson bound (z=1.645) and a target
of 0.001. Sparse traffic uses packet gaps and a smoothed loss estimate.
Versioned field 0x10 carries requests for 1–16 repairs on a randomized
1.4–2.6 second schedule, with early increases on sparse loss.

After 3001 clean packets, a receiver may request plain sparse traffic
or wider groups (up to 128 for busy senders). A gap revokes permission.
The clean interval grows after loss, with 60 ms to distinguish recovery
when penalizing wider groups. The Rust history is per session. It is
reset on reconnect. These policies are tested separately from the
binary echo checks.

## Path timing

Full and short reports on each path match the last 2048 transmitted counters. Each
sample subtracts the receiver hold time once. The smoothed RTT and
variation follow upstream's 1/8 and 1/4 filters. HARQ retries wait at least
60 ms and otherwise use smoothed RTT plus four variations. Data requests
a report every 50 ms, or every 2–50 ms with pacing. Bit 25 selects 17-byte reports, with an optional 16-byte arrival bitmap.

## Multiple UDP paths

Set `-paths 2` on the client. Rust supports 1–16 sockets to one server.
Each path has separate counters, replay filtering, RTT, reports, loss
history and pacing. All paths share a single session, reassembly and FEC.
Only a newer authenticated counter can change the server's return port.
Scheduling rotates across usable paths with loss and delay hysteresis.
The number of unanswered questions depends on sampled forward and reverse
loss. The wait on a measured path is SRTT plus four variations, at least
20 ms. A path without an RTT sample uses 300 ms. The connection-wide
keepalive timer is separate. Use `paths.py --split-ip` for two source IPs.

`paths.py` preserves the client source-port mapping through a local relay.
It sends 800-byte requests at 100/s, verifies the two path numbers,
discards all traffic on path 0 for four seconds, and allows six seconds
for both paths to carry data again. The first three seconds establish
the baseline. It checks distinct payloads, one session and no application
retries, with no FEC or pacing. `request_wires` and `reply_wires` count
packets at least 800 bytes long on each path before dropping. The
drop count includes control packets. The benchmark uses real UDP sockets
on one host, so it does not model independent physical links.

## Optional congestion control

Use `-cc` for per-path delivery sampling and pacing. The controller tracks
startup, drain, bandwidth probing and minimum RTT probing. It filters
application-limited samples, maintains a ten-round maximum and adjusts
the eight-step gain cycle using queue and delivery feedback. The loop
waits on readable sockets and pacing deadlines. The relay sheds datagrams
above 50 ms of wait or 256 queued entries.

`nix develop .#interop -c ./interop/compare-controller.sh` compares mode,
pacing gain and window against the pinned Go rate controller for 113
synthetic ACKs and four queue-trend decisions. Both enter the cycle at the same cruise offset. The
first 17 cover a steady rate, a drain and an expired minimum RTT. Four
24-ACK traces also compare the bandwidth estimate under forward queueing,
return-path delay, rate growth and application-limited traffic. The clock
and initial cruise offset are controlled. Each path tracks the minimum
one-way offset over two 10-second buckets. Late reports retain the gain
and cycle at transmission. The four-cycle history excludes incomplete
probes and discounts older observations. Attribution within an aggregate
report, competing flow detection, loss classification during drain and
resume heuristics still differ from Go.

After building with check.sh, run the following for Go→Go, Rust→Go,
Go→Rust and Rust→Rust. Each of three repetitions measures 128 sequential
128-byte echoes and 1024 windowed 1200-byte echoes (16 outstanding).
Goodput counts only valid returned application payloads, once. The
deadline for a reply is 500 ms. The harness does not retry application
messages. Startup, handshake and warmup are excluded. The Python harness
and local scheduling are part of the measurement.

```sh
nix develop .#interop -c python3 -B interop/measure.py --cc --output target/cc.json
```

For longer Linux comparisons, extract the old release into a directory
containing both commands and [build the new archive](../docs/releases.md#check-a-linux-archive-locally).
Keep the same Go commands in `target` for both measurements.

```sh
taskset -c 0-3 python3 -B interop/compare_relays.py target/relay-run target/old-bin \
  --rust-dir target/x86_64-unknown-linux-musl/release --cc --fec --paths 2 \
  --client-cpus 4,6 --server-cpus 5,7 --rounds 6 --udp-count 16384
```

Adjust the CPU lists and target triple for the host. Each sample starts
fresh processes, checks 16 warm-up replies and measures 128 serial
requests by default. It checks the specified bulk count at depth 16
against a separate echo process. Any missing or incorrect response
fails the run. The two builds
alternate order every round. Omit `--cc --fec --paths 2` to test a
single path without CC or FEC. Both profiles keep
authentication enabled and disable client calibration. Use `--latency-samples 2048`
for a longer p99 measurement. This changes the number of serial requests
only. The bulk timer still covers the same number of application bytes.

`first_ms` times the first 128-byte warm-up echo after both ports open.
Rebuild the native driver to record this field. The serial percentiles
exclude all 16 warm-up echoes. Per-process CPU time covers the entire
relay trial, including warm-up, at the kernel clock-tick resolution.
`*_peak_mib` includes startup and `*_rss_mib` samples resident memory
after the last reply, before terminating the endpoints. These Linux
measurements exclude the load generator and echo service.

### Cross-check the UDP load generator

The optional [native driver](native_udp.rs) uses the Rust standard library
for both the load generator and an echo thread. It runs the same workload
for all four pairings. Build it from the repository root in the interop
shell, then add `--native-driver target/native-udp` to the command above.

```sh
rustc --edition=2024 --test interop/native_udp.rs -o target/test-native-udp
target/test-native-udp
rustc --edition=2024 -O interop/native_udp.rs -o target/native-udp
python3 -B interop/check_native_udp.py target/native-udp
```

The driver checks every inverted byte, accepts reordered bulk replies and
rejects duplicates, unsent sequence numbers and corrupt payloads. The
three-second receive timeout, packet sizes, window depth and percentile
calculation match the Python workload. The driver reports its results over
a pipe after timing each trial. The output directory includes `driver.txt`
for native runs. Keep Python and native results separate when comparing
throughput or latency.

## Wire v2 key phases

`-pq` is a Rust-only policy flag. It requires capability bit 0 and refuses
a peer that omits it. The Go binaries advertise that capability by default.
The Rust side uses the ordinary handshake followed by the section 6
ML-KEM-768 exchange. The change from phase 0 to phase 1 occurs once per negotiated
session. Application traffic starts only after the upgrade. Reconnection
creates a new handshake and new session keys.

The responder accepts authenticated phase-zero KEM retry requests for up
to five seconds after responding, ending that window on the first valid
phase-one packet. Phase-zero application data is rejected throughout a
PQ session. The client retries at a fixed 250 ms interval for up to five
seconds. The timing and retention policies are local choices.

`phase.py` drops 20 initial ciphertext datagrams and checks the phase bit
for both directions on the same session ID before accepting an echo.
The matrix exercises Rust→Go, Go→Rust and Rust→Rust with required PQ.
Rust uses RustCrypto ml-kem 0.3.7. No independent security audit has been
performed.

## Hybrid handshake pieces

Use `-hybrid` on each Rust endpoint for section 3.7. This policy requires
authenticated pieces. It refuses a reply without them. Go v314.03 uses
pieces by default. Rust negotiates bits 0, 15, 21, 24 and 25, and
optionally bit 17 with `-fec`. Bit 15 selects the 8-byte authenticated
header. The initiator normally splits the key into 8–10 sources,
sends 2n+3 datagrams and retries with n new equations every 250 ms for
up to five seconds. The server accepts pieces from one IP per ephemeral
key and retains up to 256 assemblies for 30 seconds. A duplicate earns
no reply. A completed exchange starts directly in phase one.

`phase.py` discards two requests and two responses and checks that
application delivery uses one session with the phase bit set throughout.
Tests also cover reordering, duplicate suppression and long pieces in
thirds. The client remembers support for thirds after receiving at least
600 bytes in a single packet and receiving an acknowledgement for a
packet that large. With the same local IP and server it tries thirds for
250 ms before falling back with a fresh key. See [live measurements](results/wire.md).

## Sliding repairs

Combine `-hybrid -fec` on Rust and `-fec` on Go to negotiate bit 17.
When both endpoints advertise it, sections 5.3 and 5.12 apply. The
sender sizes repairs over 8 ms and 40 ms windows and can cover up to
60 ms of prior sources proactively. Reports include a 128-packet bitmap.
Loss history fades over two seconds. Missing sources trigger requests
after 12 ms. A late original and a decoded source share one delivery
record. The receiver accepts full and short inner DATA.

`adaptation.py` counts large wire packets for eight sparse 800-byte
requests, sends 4096 more, waits for the link to go quiet and repeats the
sparse workload. Then it drops one large request packet and verifies
recovery, resumed repairs and byte-for-byte delivery without duplicates.
The relay counts packets of at least 800 bytes without inspecting their
plaintext. Go→Go defaults to this sliding mode whenever FEC is enabled.

The local solver retains up to 4096 sources and 64 unresolved equations.
Its thinning, burst history, repair scheduling, NACK timing and memory
limits still differ from Go.

## Repair budget differential test

Run `nix develop .#interop -c ./interop/compare-budget.sh` to compare the
Rust tail calculation with upstream `fec.RepairsFor` for 7 generation
sizes and 1001 loss probabilities each. The target is 0.001 and the
repair bounds are 1 and 16. A further 1008 cases compare sliding repair
budgets with `fec.Enough`. This isolates sizing from live loss sampling.

## Multiplexed Streams

The release's UDP commands only serve packets. The independent test programs
use Go's public relay.NewClient, OpenStream and relay.NewServer with
Streams enabled and the Rust library on the other end. The build script
exports the pinned commit into a temporary directory and adds a test command.
The Go library source is unchanged. The Go server maps just one test address
to an in-process loopback TCP echo service. The Rust endpoint handles it as
events, without making a TCP connection.

```sh
nix develop .#interop -c bash -ec '
  ./interop/build-streams.sh
  cargo build --release --locked --example streams
  python3 -B interop/streams.py target/streams.csv
  python3 -B interop/streams.py target/datagrams.csv udp
'
```

The timer starts after the hybrid session handshake and includes opening
four streams, writing 65,536 bytes on each, closing the write sides, receiving
the bytewise complement and verifying EOF. The UDP relay counts encrypted
packets including handshake and control. The loss run drops large packets
5 and 71 in each direction (at least 800 bytes), regardless of their role.
Three fresh runs per pairing are in [the first CSV](results/streams.csv)
and [the rerun with gap feedback](results/streams-flow.csv).
The short transfers, Python relay and different local echo services limit
performance comparisons. Read the figures as end-to-end fixture measurements.

The second command tests Go OpenUDP and Rust open_udp on four concurrent
flows. Each sends sixteen 512-byte messages, one outstanding per flow.
Every reply must be the bytewise complement of the request for that flow.
There is no deliberate loss or application retry in this test. The Go
server maps the same fixture name to a local UDP echo service. The inline
case uses DATAGRAM frames (Go CC enabled), the packet case uses separate
DATA (Go CC disabled). The Rust peers assert the negotiated mode. These
[measurements](results/datagrams.csv) include opening the flows and receiving
all 64 replies. They exclude the hybrid handshake and do not wait for FIN.

## Incremental transport alignment

The [batch results](results/align/README.md) include independent reference
checks of stripe sizing, along with per-run UDP and Streams measurements.
Run `./interop/batch.sh name` inside the interop shell. It builds the
pinned Go clients and servers, runs Rust tests and validates all pairings.

### Directional path delays

In the interop shell, after the batch has built both commands, run

```sh
./interop/compare-paths.sh
python3 -B interop/paths.py --asymmetric --output target/asymmetric.json
python3 -B interop/paths.py --split-ip --output target/outage.json
python3 -B interop/path-results.py target/asymmetric.json target/asymmetric.csv
```

Both paths have 36 ms added to a round trip. The delay is on opposite
legs, so a sender relying on RTT cannot distinguish them. The relay swaps
the delayed legs at the midpoint. Each stage lasts four seconds at 100
echoes/s, followed by a 150 ms drain. Every echo must arrive intact.
At least 90% of the large packets in each direction after the third
second must use the faster leg. Counts include all large wire packets,
which may also include control probes and redundancy.

The second experiment uses source IPs 127.0.0.1 and 127.0.0.2. It drops
all of path 0 for four seconds. Application loss during failover is
recorded. At least 95 of the final 100 requests per stage must be echoed
and both paths must carry data before and after the interruption.

### Two-path Streams

After the Go fixture and Rust migration example are built, run
`python3 -B interop/lanes.py target/lanes.csv`. Each trial verifies the
same sixteen full-duplex 512 KiB flows as the migration case, on one
session and two distinct UDP sockets. The test runs each scenario three
times for each client/server pairing.

- The clean relay adds no deliberate impairment.
- The skew case adds 12 ms to uploads on path 1 and downloads on path 0.
- The cut starts after 1,024 large reply packets. Whichever path has
  carried more large uploads is interrupted in both directions for the
  rest of the transfer. At least 512 large packets must pass on the
  surviving path in each direction. The last column measures the time
  to its first large reply at the relay, even if it was already in flight.

Run `./interop/compare-lanes.sh` to compare the scheduler and feedback
calculations on fixed input clocks. The script builds a temporary test
in the pinned Go tree and checks its output byte for byte.
The 192 report scheduling cases include signed clock offsets and
measurements one nanosecond below, at and above the queue threshold.

Use `python3 -B interop/lanes.py target/stress.csv 30 cut` for thirty
interruption trials per pair. To exercise all three scenarios, omit
the last argument.

### Size surveys and packet sizing

`./interop/compare-calibration.sh` runs the Go calibrator on five ceilings
and twelve synthetic delivery patterns, including disjoint ranges, partial
controls, missing requests, a lower bound and silence. Rust receives the
same jittered grid. The script compares the two edges, ceiling, number of
requests and probe and reply counts. It also compares header choice, fragment
count and first and last wire lengths with Go's planner for 45,090 inputs.

`python3 -B interop/profiles.py target/profiles.csv` configures both commands
with IPv4 window 421–564 and MTU 1273. The relay discards UDP lengths
393–536 and those over 1273 after a warm-up exchange. All 335 echoes per
pair and FEC mode must match, including an interior-band final fragment and
a 65,507-byte message. The 537 columns count packets of exactly that size,
including data already that long. The test requires zero drops.

`python3 -B interop/link_checks.py mtu target/mtu.csv` runs four isolated
relays concurrently. Only the reply direction is limited to 1273 bytes.
A success requires an observed packet of exactly 1273 bytes, an observed
oversize drop, and at least ten distinct 4,132-byte replies. Elapsed time
starts after process launch, including the initial 800 ms wait. The server
can learn the ceiling from ACK bitmaps before the reverse survey finishes.

`./interop/compare-reach.sh` checks 6,144 synthetic report intervals with
32-byte buckets, early sends, different packet lengths and missing lengths.
It checks 1,280 search decisions with repeat limits, delayed recovery and
two levels of loss. Both comparisons use the pinned Go source tree.

`python3 -B interop/discovery.py target/discovery.csv` runs two automatic
surveys per pair. Both commands use CC and no manual size settings. After
a small application request the backend sends repeating groups of five
1,100-byte controls and two 410-byte payloads. The relay drops downstream
UDP lengths 393–536. The second case also drops downstream sizes over
1273. The detection clock starts after client launch, includes 800 ms
before the first request and stops at eight distinct 410-byte payloads
received by the application. Search counts include lost payloads. The
drop count includes probes. Each pair then checks 51 fresh echoes
(65,745 bytes) in order without retries, counting 537-byte wire packets
and checking the observed ceiling. The verification clock reports total
elapsed seconds from launch. Cases run concurrently across pairings.

The batch also runs `discovery.py` separately with the `dense` argument. This replaces the two 410-byte payloads per group
with six. It is a separate diagnostic. An empty detection time with zero
verified echoes means the app failed to receive eight such payloads in 90
seconds. If the calibration completed, the same verification applies.

`./interop/compare-every.sh` checks 120 retransmission delays for
unconfirmed report requests and 441 combinations of elapsed time,
requested interval and received bytes. An additional integration test
checks coalescing with an existing field and a profile that makes a
combined datagram too large or an unusable length.

## Tokio adapter

The core batch also runs the same four binary combinations through the
Tokio API with clean and lossy TCP streams, inline UDP and separate UDP.
Its CSV files are `tokio.csv` and `tokio-udp.csv`. To repeat those two
workloads after building the fixtures, run these commands.

```sh
cargo build --locked --release --features transport --example async_streams
TSUBASA_TEST_TOKIO=1 python3 -B interop/streams.py tcp.csv
TSUBASA_TEST_TOKIO=1 python3 -B interop/streams.py udp.csv udp
```

## Updating the Go reference

Run `./interop/check-upstream.sh --strict` to compare the current pin
with main. CI emits a warning when they differ and keeps testing the
reviewed revision. Inspect the intervening Go commits and the protocol
document first. Record any intentionally deferred change and its
reproducer in the [main report](results/main/README.md).

Use a separate upstream checkout. After fetching a candidate, set
`interop/upstream.rev` to its full commit ID and check out that ID in
the reference directory. Compare LICENSE and NOTICE with the pinned files.
Run `./interop/check.sh`, the relevant `compare-*.sh` scripts and a new
`./interop/batch.sh` run in the interop shell. Record the exact revision,
test conditions and raw measurements alongside the updated implementation.

## Native application matrix

Run on Linux with `nix develop .#interop`. The [profile guide](../docs/profiles.md)
lists the supported options. Use a local checkout of Mihomo containing
the [pinned commit](mihomo.rev). The build scripts export the pinned Git
trees, leaving both checkouts untouched.

```sh
git clone --no-checkout https://github.com/MetaCubeX/mihomo.git ../mihomo
./interop/build-streams.sh
./interop/build-mihomo.sh
cargo build --locked --release --features profiles --example gateway
python3 -B interop/endpoint_matrix.py target/endpoint-run
```

The default run makes three fresh process pairs per combination.
Use `--clients Go Rust --servers Go Rust` to omit Mihomo. Set `MIHOMO_REF`
for an alternate checkout or `MIHOMO_BIN` for an already built executable.
The regular core suite runs one round of each Go and Rust combination.

* Go embeds the pinned upstream `relay` API in [a fixed forwarder](gateway_oracle.go).
  The server uses `relay.ListenUDP` to request the upstream wire buffer sizes.
  The client library configures its own transport sockets.
  Earlier runs used the host default on the Go server and could lose packets
  during bursts. Compare builds with the same gateway revision.
  Rust uses the [Tokio example](../examples/gateway.rs). Both restrict
  outbound dials to the local test address. The upstream UDP relay
  commands are tested separately by the UDP matrix.
* Mihomo runs as an unmodified executable. The client uses SOCKS5 and
  the server permits only the destination IP and port. Mihomo can bind
  before it starts forwarding. The runner waits for both the listener
  and a file written by Mihomo's `-post-up` hook in its fresh temporary
  directory. The first exchange uses fresh credentials and is never retried.
* Each connection returns bytes inverted by the destination. The runner
  checks all payloads and UDP sequence numbers. No application retries
  are made. `first_ms` includes a five-byte request after the listener
  opens. Lazy clients can include key derivation there. Preconnected
  clients do this work before the measurement.
* The default workload sends 128 serial requests of 128 bytes over each
  transport. By default TCP bulk uses four simultaneous streams of 2 MiB
  each and UDP bulk uses 1,024 messages of 1,200 bytes at depth 16. Throughput
  counts one direction of checked application data divided by the
  complete echo duration in decimal Mbit/s. Percentiles are nearest rank.
* The CSV records process CPU time over the workload after the first
  exchange, with kernel clock-tick resolution. Peak resident memory
  includes startup. The `*_rss_mib` columns record resident memory at
  the end of the trial. Summary columns are medians across rounds. The
  Python driver, local TCP forwarding, runtime thread counts and SOCKS
  overhead affect these measurements. These are loopback results.

For longer runs, `--kib 8192 --udp-count 8192` sends 8 MiB per TCP
stream and checks 8,192 bulk UDP echoes. With `--latency-samples 2048`,
each protocol gets 2,048 serial requests per round. The UDP echo count
includes both serial and bulk responses. Add `--separate-target` to run
the echo threads in their own interpreter so the load generator and
echo service do not contend for the same Python interpreter lock. These
options work with both scripts. Use the same options for all builds
being compared. The default workload remains unchanged for CI.

### Compare two Rust gateways

Build the Go fixture and the release gateway as above. Save the old
Rust executable before rebuilding. Use an empty output path. This
[comparison](compare_gateways.py) alternates the order of the two
executables every round and repeats the Go → Go control with both.
The CSV files use the same columns as the application matrix.

```sh
python3 -B interop/compare_gateways.py target/comparison target/gateway-before \
  --rust-gateway target/release/examples/gateway --rounds 6 --kib 4096
```

On Linux, optional `--client-cpus` and `--server-cpus` lists run each
endpoint through `taskset`. Select CPUs available to the current user.
The driver keeps its own affinity. See the
[recorded comparison](results/main/README.md#linux-streams-batching).

## Chimera endpoints

Use [the integration guide](../docs/chimera.md) to build the two binaries.
The runner starts its own isolated processes on Linux. It needs no running
proxy or HTTP server. Set the checkout paths to the two source trees.
Run from this repository with the interop shell and the three native
fixtures built as above.

```sh
client=../Chimera_Client
server=../Chimera_Server
python3 -B interop/consumer_profiles.py "$client" "$server"
export CHIMERA_CLIENT_BIN="$client/target/release/clash-rs"
export CHIMERA_SERVER_BIN="$server/target/release/chimera_server_app"
python3 -B interop/endpoint_matrix.py target/chimera-run \
  --clients Go Rust Mihomo Chimera --servers Go Rust Mihomo Chimera --check-oversize
```

The profile check compares both Cargo locks, the pinned and local JSON
Schemas, and the actual YAML and JSON examples. It also tests invalid
entries. The benchmark uses a temporary password, random ports, a local
SOCKS5 client and an exact destination allow rule on Chimera Server.
`--check-oversize` starts an additional Go client for each selected
server and injects a 4,096-byte reply with the QUIC fixed bit. The test
requires the next two short replies to arrive on the same UDP association.

For a focused client change use `--clients Chimera --servers Go --rounds 1`.
For a listener change use `--clients Go --servers Chimera --rounds 1`.
Use full matrices for transport changes and release comparisons.
Each output directory must be new.

To test the example files themselves, run each case in a fresh Linux
network namespace with user namespaces enabled, util-linux and iproute2.
Only the new namespace's loopback interface is brought up. The IPv4
test replaces just the example secret. The IPv6 variant also changes the
peer, listener and allowed destination to `::1` and enables IPv6 on the
client. The SOCKS5 front end remains on IPv4. Both tests check that the
two allowed transports still work after a request to a forbidden port.

```sh
for ip in 127.0.0.1 ::1; do
  unshare --user --map-root-user --net -- bash -ec '
    ip link set lo up
    exec python3 -B interop/chimera_samples.py "$@"
  ' samples "$client" "$server" "$ip" || exit 1
done
```

Read the [sample results](results/main/chimera-linux/README.md) for the
measured revisions and coverage.

### Measure UDP forwarding under load

The [Linux loopback benchmark](udp-forward/README.md) runs the four Go/Rust
pairings alongside each client connected to two Chimera Server builds.
It checks payloads and per-flow source ports, separates warmup from traffic,
and reports latency percentiles, throughput, server CPU per echo and RSS.
Use the same client and CPU limits for both versions of a server.

### Compare a staged upgrade

Save the old and new Chimera executables separately. Set the four paths
below to the corresponding files. The [comparison](results/main/streams-udp/compare.py)
uses all four upgrade combinations, the four Go and Rust pairings, and
Mihomo at both ends. It rotates the order and reverses it every other
round. Use a new CSV path. The [summary](results/main/streams-udp/summarize.py)
checks for missing or duplicate trials before calculating medians.

```sh
python3 -B interop/results/main/streams-udp/compare.py target/paired.csv \
  --pinned-client "$OLD_CLIENT" --pinned-server "$OLD_SERVER" \
  --candidate-client "$NEW_CLIENT" --candidate-server "$NEW_SERVER" \
  --latency-samples 2048 --udp-count 16384 --separate-target
python3 -B interop/results/main/streams-udp/summarize.py target/paired.csv
```

The default is eight rounds. If you change `--rounds`, pass the same value
to both commands. The raw file also records total CPU time per process
and the host's CPU pressure while each pair runs, where available.
