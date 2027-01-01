//! A listener may encounter a sender holding the peer lock. Keep a
//! bounded suffix of encrypted packets for this peer until the end of
//! the receive turn. Only the listener owns this queue.
use super::*;

#[derive(Default)]
pub(super) struct Pending(Vec<(Vec<u8>, SocketAddr, Instant)>);

impl Pending {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    // Authentication and dispatch stay in arrival order. A rejected
    // packet never refreshes the peer's idle deadline.
    pub(super) fn apply(&mut self, link: &mut StreamPeer<usize>) -> Option<Instant> {
        if self.is_empty() {
            return None;
        }
        let mut last = None;
        for (mut data, source, at) in self.0.drain(..) {
            if link
                .receive_packet(crate::auth::Input::Socket(&mut data), source, at)
                .is_ok()
            {
                last = Some(at);
            }
        }
        last
    }
}

impl Driver {
    pub(in crate::transport) fn receive_listener(
        &mut self,
        data: &mut [u8],
        from: SocketAddr,
        now: Instant,
    ) {
        // A final GRO group can extend past the receive turn budget.
        if self.pending.0.len() == BATCH {
            self.finish_input();
        }
        if self.pending.is_empty()
            && let Ok(mut state) = self.shared.state.try_lock()
        {
            if state
                .link
                .receive_packet(crate::auth::Input::Socket(data), from, now)
                .is_ok()
            {
                self.heard = now;
                self.next = Some(now);
            }
            return;
        }
        // After contention, keep the rest in order for a single lock
        // acquisition in drive(), including packets on a retired path.
        self.pending.0.push((data.to_vec(), from, now));
    }

    pub(in crate::transport) fn finish_input(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let latest = self.pending.apply(&mut self.shared.lock().link);
        if let Some(at) = latest {
            self.activate(at);
        }
    }
}

#[cfg(test)]
mod tests;
