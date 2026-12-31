use super::*;
use peer::{Channel, State};

/// A reliable byte stream with independent read and write shutdown.
pub struct Stream(pub(super) Handle);
/// A best-effort UDP flow with one remote target. The caller owns message
/// boundaries. Empty messages are distinct from an end of stream.
pub struct Datagram(pub(super) Handle);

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
            .map(|ch| (ch.reader.take(), ch.writer.take()));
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
        if state.closed {
            return;
        }
        let conn = state.link.connection();
        if !channel.udp {
            conn.consumed_by_app(self.id, channel.unread());
        }
        if channel.eof || channel.error {
            let _ = conn.finish(self.id);
            let _ = conn.release(self.id);
        } else if channel.fin || channel.udp {
            // Allow a half-close to reach the other end. The driver
            // discards late data and reaps an unresponsive peer.
            let _ = conn.finish(self.id);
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
    fn channel(&mut self, id: u64) -> io::Result<&mut Channel> {
        if self.closed {
            return Err(closed());
        }
        self.flows
            .get_mut(&id)
            .filter(|c| !c.error)
            .ok_or_else(closed)
    }
}
fn register(slot: &mut Option<Waker>, cx: &Context<'_>) {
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
        let mut accepted = 0;
        // Release the peer lock between scheduling turns, even if an
        // application hands us a much larger backlog.
        for batch in data.chunks(crate::session::STREAM_BURST) {
            accepted += self.send_ready(batch)?;
        }
        Ok(accepted)
    }

    fn send_ready(&self, data: &[&[u8]]) -> io::Result<usize> {
        if let [one] = data {
            return self.send_if_fits(one).map(usize::from);
        }
        let Handle { peer, id } = &self.0;
        let mut state = peer.lock();
        let channel = state.channel(*id)?;
        if channel.eof || channel.fin {
            return Err(ErrorKind::BrokenPipe.into());
        }
        if !state.link.session().separate_datagrams() {
            drop(state);
            return data
                .iter()
                .try_fold(0, |n, p| Ok(n + usize::from(self.send_if_fits(p)?)));
        }
        let socket = peer.socket.upgrade().ok_or_else(closed)?;
        let State {
            link, seq, remote, ..
        } = &mut *state;
        let token = link.connection().token();
        let result =
            link.session_mut()
                .send_stream_batch(&socket, *remote, seq, (token, *id), data);
        peer.schedule();
        result.map_err(protocol)
    }

    /// Queue one message on the negotiated packet or inline path.
    pub fn send(&self, data: &[u8]) -> io::Result<()> {
        let Handle { peer, id } = &self.0;
        let mut state = peer.lock();
        let channel = state.channel(*id)?;
        if channel.eof || channel.fin {
            return Err(ErrorKind::BrokenPipe.into());
        }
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
        } else {
            state
                .link
                .connection()
                .send_datagram(*id, data)
                .map_err(protocol)?;
        }
        peer.schedule();
        Ok(())
    }
    /// Receive a whole message. One receiver may wait at a time.
    pub async fn recv(&mut self) -> io::Result<Vec<u8>> {
        std::future::poll_fn(|cx| self.poll_recv(cx)).await
    }
    /// Receive one datagram from a custom Stream implementation. A pending
    /// call records the current task's waker without consuming a message.
    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<Vec<u8>>> {
        let mut state = self.0.peer.lock();
        let channel = state.channel(self.0.id)?;
        if let Some(packet) = channel.incoming.pop_front() {
            return Poll::Ready(Ok(packet));
        }
        if channel.eof {
            return Poll::Ready(Err(ErrorKind::UnexpectedEof.into()));
        }
        register(&mut channel.reader, cx);
        Poll::Pending
    }
    pub fn reset(&self) {
        self.0.reset();
    }
}
