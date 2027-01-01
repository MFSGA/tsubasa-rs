use super::*;
use peer::{Channel, State};

pub(super) mod coalesce;

/// A reliable byte stream with independent read and write shutdown.
pub struct Stream(pub(super) Handle);
/// A best-effort UDP flow with one remote target. The caller owns message
/// boundaries. Empty messages are distinct from an end of stream.
pub struct Datagram(pub(super) Handle, pub(super) Inbox, coalesce::Slot);

pub(super) struct Handle {
    pub peer: Arc<Shared>,
    pub id: u64,
}
impl Handle {
    fn shutdown(&self) -> io::Result<()> {
        let mut state = self.peer.lock();
        let channel = state.channel(self.id)?;
        if !channel.fin {
            channel.fin = true;
            state.link.connection().finish(self.id).map_err(protocol)?;
            self.peer.schedule();
        }
        Ok(())
    }
    fn reset(&self) {
        let mut state = self.peer.lock();
        state.reset(self.id);
        let wakes = state
            .flows
            .get_mut(&self.id)
            .map(|ch| (ch.finish_reader(), ch.writer.take()));
        drop(state);
        if let Some((reader, writer)) = wakes {
            if let Some(w) = reader {
                w.wake();
            }
            if let Some(w) = writer {
                w.wake();
            }
        }
        self.peer.schedule();
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        let mut state = self.peer.lock();
        let Some(mut channel) = state.flows.remove(&self.id) else {
            return;
        };
        if self.peer.closed.load(Ordering::Acquire) {
            return;
        }
        let conn = state.link.connection();
        if channel.udp.is_none() {
            conn.consumed_by_app(self.id, channel.unread());
        }
        if channel.eof || channel.error {
            let _ = conn.finish(self.id);
            let _ = conn.release(self.id);
        } else if channel.fin || channel.udp.is_some() {
            // Allow a half-close to reach the other end. The driver
            // discards late data and reaps an unresponsive peer.
            let _ = conn.finish(self.id);
            channel.udp = None;
            channel.incoming.clear();
            channel.start = 0;
            channel.abandoned = Some(Instant::now());
            state.flows.insert(self.id, channel);
        } else {
            let _ = conn.reset(self.id, 1);
            let _ = conn.release(self.id);
        }
        self.peer.schedule();
    }
}
impl State {
    fn check_datagram(&mut self, id: u64) -> io::Result<()> {
        let channel = self.channel(id)?;
        if channel.eof || channel.fin {
            return Err(ErrorKind::BrokenPipe.into());
        }
        Ok(())
    }

    fn channel(&mut self, id: u64) -> io::Result<&mut Channel> {
        // Shared::close marks every channel failed under this same lock.
        self.flows
            .get_mut(&id)
            .filter(|c| !c.error)
            .ok_or_else(closed)
    }
}
pub(super) fn register(slot: &mut Option<Waker>, cx: &Context<'_>) {
    if slot.as_ref().is_none_or(|w| !w.will_wake(cx.waker())) {
        *slot = Some(cx.waker().clone());
    }
}

impl Stream {
    /// Reject a stream, for example when the target is forbidden.
    pub fn reset(&self) {
        self.0.reset();
    }
}
impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let Handle { peer, id } = &self.0;
        let mut state = peer.lock();
        let channel = state.channel(*id)?;
        let before = buf.remaining();
        while buf.remaining() > 0 {
            let Some(chunk) = channel.incoming.front() else {
                break;
            };
            let n = (chunk.len() - channel.start).min(buf.remaining());
            buf.put_slice(&chunk[channel.start..channel.start + n]);
            channel.start += n;
            if channel.start == chunk.len() {
                channel.incoming.pop_front();
                channel.start = 0;
            }
        }
        let n = before - buf.remaining();
        if n > 0 {
            let conn = state.link.connection();
            conn.consumed_by_app(*id, n);
            if conn.has_pending(0) {
                peer.schedule();
            }
        } else if !channel.eof {
            register(&mut channel.reader, cx);
            return Poll::Pending;
        }
        Poll::Ready(Ok(()))
    }
}
impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let Handle { peer, id } = &self.0;
        let mut state = peer.lock();
        if state.channel(*id)?.fin {
            return Poll::Ready(Err(ErrorKind::BrokenPipe.into()));
        }
        let n = state.link.connection().write(*id, data).map_err(protocol)?;
        if n == 0 {
            register(&mut state.channel(*id)?.writer, cx);
            state.writers_waiting = true;
            return Poll::Pending;
        }
        peer.schedule();
        Poll::Ready(Ok(n))
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Handle { peer, id } = &self.0;
        let mut state = peer.lock();
        let pending = state.link.connection().has_pending(*id);
        let channel = state.channel(*id)?;
        if pending {
            register(&mut channel.writer, cx);
            state.writers_waiting = true;
            Poll::Pending
        } else {
            Poll::Ready(Ok(()))
        }
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.0.shutdown()?;
        self.as_mut().poll_flush(cx)
    }
}
impl Datagram {
    pub(super) fn new(handle: Handle, inbox: Inbox) -> Self {
        Self(handle, inbox, coalesce::Slot::default())
    }

    /// Best-effort forwarding, as in the Go relay. Return false if a
    /// single oversized message was dropped. Keep terminal errors visible.
    pub fn send_if_fits(&self, data: &[u8]) -> io::Result<bool> {
        match self.send(data) {
            Ok(()) => Ok(true),
            Err(e)
                if e.get_ref()
                    .is_some_and(|cause| cause.is::<crate::streams::DatagramTooLarge>()) =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// Forward ready datagrams, skipping oversize messages. Returns the
    /// number accepted, including any still queued by the inline mode.
    /// A socket error can follow a partially sent batch. Do not resend it.
    pub fn send_batch_if_fits(&self, data: &[&[u8]]) -> io::Result<usize> {
        self.send_batch(data, None)
    }

    /// Like [Self::send_batch_if_fits], recording local acceptance for each
    /// input, even when a later send fails. The slices must have equal lengths.
    /// Protocol size rejection, an incomplete write on terminal error or
    /// an unattempted message gives false. Do not retry a partial message.
    /// As for [Self::send_if_fits], local acceptance includes inline queueing
    /// and nonterminal path MTU feedback (`EMSGSIZE`). It is not a delivery
    /// receipt.
    pub fn send_batch_tracked(&self, data: &[&[u8]], accepted: &mut [bool]) -> io::Result<usize> {
        accepted.fill(false);
        if accepted.len() != data.len() {
            return Err(invalid("expected one status per datagram"));
        }
        self.send_batch(data, Some(accepted))
    }

    fn send_batch(&self, data: &[&[u8]], status: Option<&mut [bool]>) -> io::Result<usize> {
        let mut accepted = 0;
        let mut flags = status.map(|s| s.chunks_mut(crate::session::STREAM_BURST));
        // Release the peer lock between scheduling turns, even if an
        // application hands us a much larger backlog.
        for batch in data.chunks(crate::session::STREAM_BURST) {
            accepted += self.send_ready(batch, flags.as_mut().and_then(Iterator::next))?;
        }
        Ok(accepted)
    }

    fn send_ready(&self, data: &[&[u8]], status: Option<&mut [bool]>) -> io::Result<usize> {
        if let [one] = data {
            let sent = self.send_if_fits(one)?;
            if let Some(flags) = status {
                flags[0] = sent;
            }
            return Ok(usize::from(sent));
        }
        let Handle { peer, id } = &self.0;
        let mut state = peer.lock();
        state.check_datagram(*id)?;
        if !state.link.session().separate_datagrams() {
            drop(state);
            let mut status = status;
            let mut accepted = 0;
            for (i, packet) in data.iter().enumerate() {
                let sent = self.send_if_fits(packet)?;
                if let Some(flags) = &mut status {
                    flags[i] = sent;
                }
                accepted += usize::from(sent);
            }
            return Ok(accepted);
        }
        let socket = peer.socket.upgrade().ok_or_else(closed)?;
        let State {
            link, seq, remote, ..
        } = &mut *state;
        let token = link.connection().token();
        let result =
            link.session_mut()
                .send_stream_batch(&socket, *remote, seq, (token, *id), data, status);
        peer.after_packet(&state);
        result.map_err(protocol)
    }

    /// Queue one message on the negotiated packet or inline path.
    pub fn send(&self, data: &[u8]) -> io::Result<()> {
        let Handle { peer, id } = &self.0;
        let mut state = peer.lock();
        state.check_datagram(*id)?;
        if state.link.session().separate_datagrams() {
            let token = state.link.connection().token();
            let seq = state.seq;
            let remote = state.remote;
            let result = state.link.session_mut().send_stream_datagram(
                peer.socket.upgrade().ok_or_else(closed)?.as_ref(),
                remote,
                seq,
                token,
                *id,
                data,
            );
            // Size rejection happens before emitting or queuing any frame.
            if !matches!(&result, Err(e) if e.is::<crate::streams::DatagramTooLarge>()) {
                state.seq = seq.wrapping_add(1);
            }
            result.map_err(protocol)?;
            peer.after_packet(&state);
            return Ok(());
        }
        state
            .link
            .connection()
            .send_datagram(*id, data)
            .map_err(protocol)?;
        peer.schedule();
        Ok(())
    }
    /// Receive a whole message. One receiver may wait at a time.
    pub async fn recv(&mut self) -> io::Result<Vec<u8>> {
        std::future::poll_fn(|cx| self.poll_recv(cx)).await
    }

    /// Append up to `limit` whole messages, waiting for the first only.
    /// A zero limit returns immediately. Cancelling while pending takes no
    /// messages. End of stream is reported as in [Self::recv].
    pub async fn recv_many(&mut self, out: &mut Vec<Vec<u8>>, limit: usize) -> io::Result<usize> {
        if limit == 0 {
            return Ok(0);
        }
        std::future::poll_fn(|cx| {
            self.1.poll(cx, &self.0.peer.closed, |queue| {
                let count = limit.min(queue.len());
                if count == 0 {
                    return None;
                }
                out.extend(queue.drain(..count));
                Some(count)
            })
        })
        .await
    }

    /// Receive one datagram from a custom Stream implementation. A pending
    /// call records the current task's waker without consuming a message.
    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<Vec<u8>>> {
        self.1.poll(cx, &self.0.peer.closed, VecDeque::pop_front)
    }
    pub fn reset(&self) {
        self.0.reset();
    }
}
