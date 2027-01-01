# Tokio Streams

Enable the optional `transport` Cargo feature. The low-level Wire v2
and Streams modules also work without Tokio. The adapter uses a shared
UDP I/O task per listener or client. A connection has one authenticated
peer and one stream token. The adapter accepts ordinary native framing
with the hybrid handshake. TUN, outer look modes and obfuscation are
outside this adapter.

## Client

Derive a key at configuration time. The password constructor runs the
memory-hard derivation on a blocking worker. The adapter shares two
derivation slots across clients and listeners. Each worker uses 64 MiB of
Argon2 memory and holds its slot until it finishes, even if the caller
times out. Applications that call `keys::derive_psk` directly own their
own concurrency limit. A client can open many
TCP streams and UDP flows. The TCP methods return when OPEN is queued.
A target rejected at the server is reported by subsequent I/O.

```rust,no_run
use std::{io, net::SocketAddr};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tsubasa_wire_research::transport::{Client, ClientConfig, User};
use zeroize::Zeroizing;

async fn exchange(addr: SocketAddr, password: Zeroizing<String>) -> io::Result<()> {
    let user = User::from_password("example".into(), password).await?;
    let client = Client::connect(addr, user.key, ClientConfig::default()).await?;
    let mut flow = client.open_tcp("echo.test:7")?;
    flow.write_all(b"ping").await?;
    flow.shutdown().await?;
    let mut response = [0; 4];
    flow.read_exact(&mut response).await?;
    let mut udp = client.open_udp("echo.test:7")?;
    udp.send(b"ping")?;
    let _response = udp.recv().await?;
    Ok(())
}
```

Pass a vector of dedicated sockets to `Client::connect_on` for host
routing marks or interface selection. It takes ownership. The vector
length must equal `ClientConfig::paths` (1–16). Use `open_background`
for low priority traffic. A client represents one session. When
`is_closed()` returns true, create a new client for future opens.
Interrupted application requests are never replayed by this API.

## Server

Use `Listener::bind` or supply an already bound socket to
`Listener::from_socket`. Both start a background driver. Dropping their
listener requests cancellation. For immediate port reuse, call
`Listener::prepare` and poll its driver and incoming queue together in the
task that owns the service. Dropping this driver releases the sockets
without waiting for another task to run. Closing the queue also stops it.

If a writer holds the session lock, the listener can defer up to 32 wire
packets for that peer during the current receive turn. It processes them
in arrival order before replacing the session or checking it for expiry.
Only accepted packets refresh the idle timeout. This buffer does not
change the per-flow receive queue limit.

On a UDP flow, `send_if_fits` returns `Ok(false)` for a single oversized
message. Drop that message and keep the flow. Account for delivered
bytes only on successful queueing. Other errors still propagate.

For one ready reply per flow, `Datagram::send_coalesced_if_fits` can
share a socket burst across flows of the same server session on Linux.
It may yield once to other ready tasks. It never waits for a batch to fill.
A burst holds up to sixteen messages of at most 1,200 bytes each. Larger
messages and inline mode use the normal send path. The flow ID, packet
sequence and acceptance status are still tracked per datagram.

To avoid a payload copy when queueing, lend a reusable receive buffer.
Record its length first, then call
`flow.send_coalesced_buffer_if_fits(&mut reply, || bytes += n).await?`.
The original contents and capacity are restored on return, error or
cancellation. Framing still writes into a separate packet buffer.

On Linux, a sending thread can retain up to 15 spare packet buffers of
at most 2,048 bytes each, in addition to one per session. Only completed
writes contribute to this pool. The spares have zero length and are
reinitialized before use. The thread can also reuse the storage of one
empty reply queue and one empty packet batch. These retain no messages,
callbacks or references to a peer. None of this storage is shared between
threads during dispatch.

On a single path, equal-sized reply data frames of 128 to 999 bytes
on the wire can share one Linux UDP segmentation request, up to eight
frames at a time. The receiver still gets individual datagrams. A failed
request falls back to sending the unsent datagrams separately.

The acceptance callback runs once for a locally accepted reply, even if
the future is dropped after another task sent it. Cancelling a queued
write before dispatch removes it without calling the callback. Keep the
callback short and synchronous. For example, use
`flow.send_coalesced_if_fits(&data, || bytes += data.len()).await?`.
A terminal error can follow acceptance. Do not retry the message.

When several messages are ready, `Datagram::send_batch_if_fits(&[&[u8]])`
accepts them in one call. The result counts messages accepted locally.
An oversized message is skipped and subsequent messages still run.
One empty slice in the batch sends one empty datagram. An empty batch
sends nothing. After a socket error some messages may already have
left the host, so do not retry the entire batch.

Use `Datagram::send_batch_tracked` when each message needs separate
accounting. Supply a mutable boolean slice with one entry per input.
The call overwrites the slice, including when it returns an error.
Count only entries marked true. They indicate local acceptance, including
inline queueing. As with `send_if_fits`, a protocol size rejection gives
false, while a kernel `EMSGSIZE` signal updates the path MTU and still
counts as local acceptance. Only the wire byte counters exclude those
unsent frames. After a terminal error a false entry can describe a
partially emitted message. Do not use these flags as delivery receipts.

`Datagram::recv_many` appends up to the requested number of whole
messages to a reusable vector. It waits only for the first one, leaves
the rest in order and returns the number appended. A zero limit returns
immediately. The caller still applies routing and policy per message.

The [gateway](../examples/gateway.rs) awaits the first packet and uses
`try_recv` to collect the rest without waiting. On Linux, eligible
single-path packet flows share the Streams sender's UDP segmentation
and `sendmmsg` fallback. Each wire packet has its own authentication
tag. Inline mode retains its existing congestion and FEC scheduling.

Each user has a unique name and derived key.
Authorize the authenticated user, network and destination at the point
of use. Resolve domains under the same rules as other inbound requests
and validate the resulting IP before dialing. The adapter never opens
a destination socket. An application can reject a flow with `reset()`.

```rust,no_run
use std::{io, net::SocketAddr};
use tsubasa_wire_research::transport::{Flow, Listener, ServerConfig, User};

async fn accept_local_test(addr: SocketAddr, user: User) -> io::Result<()> {
    let mut listener = Listener::bind(addr, vec![user], ServerConfig::default())?;
    loop {
        let next = listener.accept().await?;
        match next.flow {
            Flow::Tcp(mut stream) if next.target == "echo.test:7" => {
                tokio::spawn(async move {
                    let (mut input, mut output) = tokio::io::split(&mut stream);
                    tokio::io::copy(&mut input, &mut output).await
                });
            }
            Flow::Tcp(stream) => stream.reset(),
            Flow::Udp(flow) => flow.reset(),
        }
    }
}
```

Keep the listener alive while servicing flows. Set application deadlines
on reads, writes and outbound dials. A listener defaults to 128 session
slots and a 120-second idle timeout. Each stream can receive 8 MiB
before the application returns credit, up to 32 MiB across a connection.
The listener hands off up to 32 new flows per turn across all sessions.
It gives the application a chance to drain the 256-slot accept queue
before resuming pending events. A full queue still rejects extra flows.
When polling the driver from `Listener::prepare` in the same task as the
receiver, service queued flows first and dispatch their work separately.

During setup, separate UDP packets can arrive before the first Streams
packet. The listener preserves up to 32 of these early packets regardless
of size. It can keep up to 256 when the total fits in 256 KiB. This queue
belongs to one pending session. The connection still checks the token
and stream ID before delivery.

The adapter bounds incoming UDP queues at 64 messages per flow. The
oldest message is discarded on overflow. UDP delivery and ordering
remain best effort. Use a single reader for each flow.

See [the complete fixture](../examples/async_streams.rs) and
[adapter tests](../tests/transport.rs) for independent half-close, wrong
credentials, rejection, backpressure, and client-selected paths.
