//! Share one packet-mode socket burst among flows on the same peer.
//! The queue lock is never held while acquiring the session lock. Sending,
//! completing receipts and cancelling pending entries use the session lock.
use super::*;
use tokio::sync::oneshot;

const LIMIT: usize = 16;
const MAX_PAYLOAD: usize = 1200;
const _: () = assert!(LIMIT <= crate::session::STREAM_BURST);

// An error can follow local acceptance (e.g. a failed delivery probe).
type Receipt = (bool, io::Result<()>);

struct Job {
    id: u64,
    bytes: Vec<u8>,
    tx: oneshot::Sender<Receipt>,
}

#[derive(Default)]
pub(in crate::transport) struct Replies {
    active: AtomicBool,
    jobs: Mutex<Vec<Job>>,
}

impl Replies {
    pub(in crate::transport) fn observe(&self, state: &State) {
        // A stale hint can cost a scheduling turn. It does not authorize
        // a send. Recheck each channel under the session lock at dispatch.
        self.active.store(
            cfg!(target_os = "linux")
                && state.flows.len() >= 4
                && state.link.session().separate_datagrams(),
            Ordering::Relaxed,
        );
    }

    fn enqueue(&self, id: u64, data: &[u8]) -> Option<(oneshot::Receiver<Receipt>, bool)> {
        if data.len() > MAX_PAYLOAD || !self.active.load(Ordering::Relaxed) {
            return None;
        }
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.len() == LIMIT {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        jobs.push(Job {
            id,
            bytes: data.to_vec(),
            tx,
        });
        Some((rx, jobs.len() == LIMIT))
    }

    fn flush(&self, peer: &Shared, state: &mut State) {
        let mut jobs = std::mem::take(&mut *self.jobs.lock().unwrap());
        // A reset affects only that flow. Keep all other jobs in order.
        for i in (0..jobs.len()).rev() {
            if let Err(error) = state.check_datagram(jobs[i].id) {
                let _ = jobs.remove(i).tx.send((false, Err(error)));
            }
        }
        if jobs.is_empty() {
            return;
        }
        let Some(socket) = peer.socket.upgrade() else {
            return; // Dropping the senders reports a closed session.
        };
        let State {
            link, seq, remote, ..
        } = state;
        let token = link.connection().token();
        let mut receipts = [const { (false, Ok(())) }; LIMIT];
        let packets = jobs.iter().map(|job| (job.id, job.bytes.as_slice()));
        link.session_mut().send_stream_replies(
            &socket,
            *remote,
            seq,
            token,
            packets,
            &mut receipts[..jobs.len()],
        );
        peer.after_packet(state);
        for (job, (sent, result)) in jobs.into_iter().zip(receipts) {
            let _ = job.tx.send((sent, result.map_err(protocol)));
        }
    }
}

struct Pending<'a, F: FnOnce()> {
    peer: &'a Shared,
    rx: oneshot::Receiver<Receipt>,
    on_accept: Option<F>,
}

impl<F: FnOnce()> Pending<'_, F> {
    fn collect(&mut self) -> Receipt {
        if let Ok(result) = self.rx.try_recv() {
            return result;
        }
        let mut state = self.peer.lock();
        if let Ok(result) = self.rx.try_recv() {
            return result;
        }
        self.peer.replies.flush(self.peer, &mut state);
        self.rx
            .try_recv()
            .unwrap_or_else(|_| (false, Err(closed())))
    }

    fn finish(&mut self, sent: bool) {
        if let Some(callback) = self.on_accept.take()
            && sent
        {
            callback();
        }
    }
}

impl<F: FnOnce()> Drop for Pending<'_, F> {
    fn drop(&mut self) {
        if self.on_accept.is_none() {
            return;
        }
        // No waker is registered on a receipt. A task can be cancelled
        // while another task flushes its packet. Serialize with dispatch,
        // then account for the accepted result outside both locks.
        let sent = {
            let _state = self.peer.lock();
            self.rx.close();
            match self.rx.try_recv() {
                Ok((sent, _)) => sent,
                Err(_) => {
                    self.peer
                        .replies
                        .jobs
                        .lock()
                        .unwrap()
                        .retain(|job| !job.tx.is_closed());
                    false
                }
            }
        };
        self.finish(sent);
    }
}

impl Datagram {
    /// Send one UDP reply, optionally sharing a socket write with other
    /// ready flows on the same server session. May yield once without
    /// waiting for a timer or another packet. Larger messages and inline
    /// sessions use [Self::send_if_fits] directly.
    ///
    /// Calls `on_accept` exactly once for a locally accepted datagram,
    /// including if another task sent it before this future was dropped.
    /// Cancelling before dispatch removes the queued message. The callback
    /// runs outside transport locks and must not block or panic.
    pub async fn send_coalesced_if_fits(
        &mut self,
        data: &[u8],
        on_accept: impl FnOnce(),
    ) -> io::Result<bool> {
        let Handle { peer, id } = &self.0;
        let Some((rx, full)) = peer.replies.enqueue(*id, data) else {
            let sent = self.send_if_fits(data)?;
            if sent {
                on_accept();
            }
            return Ok(sent);
        };
        let mut pending = Pending {
            peer,
            rx,
            on_accept: Some(on_accept),
        };
        if !full {
            tokio::task::yield_now().await;
        }
        let (sent, result) = pending.collect();
        pending.finish(sent);
        result.map(|()| sent)
    }
}

#[cfg(test)]
mod tests;
