//! Share one packet-mode socket burst among flows on the same peer.
//! The queue lock is never held while acquiring the session lock. Sending,
//! completing receipts and cancelling pending entries use the session lock.
use super::*;
use std::sync::OnceLock;

const LIMIT: usize = 16;
const MAX_PAYLOAD: usize = 1200;
const _: () = assert!(LIMIT <= crate::session::STREAM_BURST);

// An error can follow local acceptance (e.g. a failed delivery probe).
type Receipt = (bool, io::Result<()>);

struct Job {
    id: u64,
    bytes: Vec<u8>,
    receipt: OnceLock<Receipt>,
}

impl Job {
    fn complete(&self, sent: bool, result: io::Result<()>) {
        self.receipt.set((sent, result)).expect("duplicate receipt");
    }
}

// A Datagram has at most one coalesced send in progress. Only an idle,
// exclusively owned job can be in the slot. Allocate it on first use.
#[derive(Default)]
pub(super) struct Slot(Option<Arc<Job>>);

enum Payload<'a> {
    Borrowed(&'a [u8]),
    Buffer(&'a mut Vec<u8>),
}

impl Payload<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Borrowed(data) => data,
            Self::Buffer(data) => data,
        }
    }
}

#[derive(Default)]
pub(in crate::transport) struct Replies {
    active: AtomicBool,
    jobs: Mutex<Vec<Arc<Job>>>,
}

// Multiple senders can refill the peer queue while a batch is dispatched.
// Exchange it with an empty allocation from this thread. No jobs,
// callbacks or buffers survive the drain.
thread_local! {
    static JOBS: std::cell::Cell<Vec<Arc<Job>>> = const { std::cell::Cell::new(Vec::new()) };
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

    fn enqueue(
        &self,
        id: u64,
        data: &mut Payload<'_>,
        slot: &mut Slot,
    ) -> Option<(Arc<Job>, bool)> {
        if data.bytes().len() > MAX_PAYLOAD || !self.active.load(Ordering::Relaxed) {
            return None;
        }
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.len() == LIMIT {
            return None;
        }
        let mut job = slot.0.take().unwrap_or_else(|| {
            Arc::new(Job {
                id,
                bytes: Vec::new(),
                receipt: OnceLock::new(),
            })
        });
        let entry = Arc::get_mut(&mut job).expect("idle reply is exclusive");
        match data {
            Payload::Borrowed(bytes) => {
                entry.bytes.clear();
                entry.bytes.extend_from_slice(bytes);
            }
            Payload::Buffer(buffer) => std::mem::swap(&mut entry.bytes, buffer),
        }
        jobs.push(Arc::clone(&job));
        Some((job, jobs.len() == LIMIT))
    }

    fn flush(&self, peer: &Shared, state: &mut State) {
        let spare = JOBS.try_with(std::cell::Cell::take).unwrap_or_default();
        let mut jobs = std::mem::replace(&mut *self.jobs.lock().unwrap(), spare);
        // A reset affects only that flow. Keep all other jobs in order.
        for i in (0..jobs.len()).rev() {
            if let Err(error) = state.check_datagram(jobs[i].id) {
                jobs.remove(i).complete(false, Err(error));
            }
        }
        if jobs.is_empty() {
            return;
        }
        let Some(socket) = peer.socket.upgrade() else {
            for job in jobs {
                job.complete(false, Err(closed()));
            }
            return;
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
        for (job, (sent, result)) in jobs.drain(..).zip(receipts) {
            job.complete(sent, result.map_err(protocol));
        }
        debug_assert!(jobs.is_empty());
        let _ = JOBS.try_with(|slot| slot.set(jobs));
    }
}

struct Pending<'a, F: FnOnce()> {
    peer: &'a Shared,
    job: Option<Arc<Job>>,
    slot: &'a mut Slot,
    data: Payload<'a>,
    on_accept: Option<F>,
}

impl<F: FnOnce()> Pending<'_, F> {
    fn finish(&mut self, dispatch: bool) -> Option<Receipt> {
        let mut job = self.job.take()?;
        // Only the queue or its flusher can have the second reference.
        // A completed job is usually already exclusive when we resume.
        let entry = if let Some(entry) = Arc::get_mut(&mut job) {
            entry
        } else {
            let mut state = self.peer.lock();
            if job.receipt.get().is_none() {
                if dispatch {
                    self.peer.replies.flush(self.peer, &mut state);
                } else {
                    self.peer
                        .replies
                        .jobs
                        .lock()
                        .unwrap()
                        .retain(|other| !Arc::ptr_eq(other, &job));
                }
            }
            Arc::get_mut(&mut job).expect("dispatch released the reply")
        };
        if let Payload::Buffer(buffer) = &mut self.data {
            std::mem::swap(&mut entry.bytes, buffer);
        }
        let receipt = entry.receipt.take();
        self.slot.0 = Some(job);
        if let Some(callback) = self.on_accept.take()
            && matches!(receipt, Some((true, _)))
        {
            callback();
        }
        receipt
    }
}

impl<F: FnOnce()> Drop for Pending<'_, F> {
    fn drop(&mut self) {
        self.finish(false);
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
        self.coalesce(Payload::Borrowed(data), on_accept).await
    }

    /// Like [Self::send_coalesced_if_fits], but lend the entire receive
    /// buffer to the queue without copying its payload. The original
    /// contents and allocation are restored on return, error or cancellation.
    pub async fn send_coalesced_buffer_if_fits(
        &mut self,
        data: &mut Vec<u8>,
        on_accept: impl FnOnce(),
    ) -> io::Result<bool> {
        self.coalesce(Payload::Buffer(data), on_accept).await
    }

    async fn coalesce(
        &mut self,
        mut data: Payload<'_>,
        on_accept: impl FnOnce(),
    ) -> io::Result<bool> {
        let Handle { peer, id } = &self.0;
        let Some((job, full)) = peer.replies.enqueue(*id, &mut data, &mut self.2) else {
            let sent = self.send_if_fits(data.bytes())?;
            if sent {
                on_accept();
            }
            return Ok(sent);
        };
        let mut pending = Pending {
            peer,
            job: Some(job),
            slot: &mut self.2,
            data,
            on_accept: Some(on_accept),
        };
        if !full {
            tokio::task::yield_now().await;
        }
        let (sent, result) = pending.finish(true).ok_or_else(closed)?;
        result.map(|()| sent)
    }
}

#[cfg(test)]
mod tests;
