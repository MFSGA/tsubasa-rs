//! Per-path routing for a single authenticated session. Wire v2 §4.1 and §5.3.
use super::*;
use crate::{auth::PATHS, path::Path};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Route {
    open: bool,
    active: bool,
    socket: Option<UdpSocket>,
    peer: Option<SocketAddr>,
    pub(super) path: Path,
    pub(super) reach: calibration::Reach,
    pub(super) stats: Stats,
    last_question: Option<Instant>,
    waiting: Option<Instant>,
    questions: u32,
    retries: u32,
}

impl Route {
    fn silent(&self, now: Instant) -> bool {
        let wait = Duration::from_millis(300).max(self.path.srtt * 3);
        self.questions >= 2 && self.waiting.is_some_and(|t| now.duration_since(t) >= wait)
    }
    fn probe_due(&self, now: Instant, busy: bool) -> bool {
        if !self.open {
            return false;
        }
        let interval = if self.silent(now) {
            Duration::from_secs(1 << self.retries.min(5))
        } else if self.path.last_answer.is_none() && self.questions < 3 {
            Duration::from_millis(10)
        } else if self.waiting.is_some() || busy {
            Duration::from_millis(if self.active { 250 } else { 100 })
        } else {
            Duration::from_secs(5)
        };
        self.last_question
            .is_none_or(|at| now.duration_since(at) >= interval)
    }
    fn report(&mut self, value: &[u8], now: Instant) {
        let last = self.path.last_answer;
        let prior_loss = self.path.loss;
        let returning = self.silent(now);
        self.reach.report(value, now);
        self.path.report(value, now);
        if self.path.last_answer != last {
            // Start a fresh interval on recovery. The missing counters span
            // an outage, not the loss rate of the path now answering again.
            if returning {
                self.path.loss = prior_loss;
            }
            self.retries = 0;
            self.waiting = None;
            self.questions = 0;
        }
    }
}

pub(super) struct Routes {
    pub(super) entries: Vec<Route>,
    turn: usize,
    busy: Option<Instant>,
}
impl Default for Routes {
    fn default() -> Self {
        Self {
            entries: vec![Route {
                open: true,
                active: true,
                ..Default::default()
            }],
            turn: 0,
            busy: None,
        }
    }
}
impl Routes {
    pub(super) fn add(&mut self, socket: &UdpSocket) -> R<()> {
        socket.peer_addr()?;
        if self.entries.len() >= PATHS {
            return Err("invalid path".into());
        }
        let mut route = Route {
            open: true,
            socket: Some(socket.try_clone()?),
            ..Default::default()
        };
        if self.entries[0].path.pacer.is_some() {
            route.path.pacer = Some(Default::default());
        }
        self.entries.push(route);
        Ok(())
    }
    // Only called after authentication and replay checks. Older packets on a
    // previous port may deliver data but must not move the return address.
    pub(super) fn learn(&mut self, id: usize, addr: Option<SocketAddr>, counter: u64) -> R<()> {
        if id >= PATHS {
            return Err("path number".into());
        }
        if let Some(addr) = addr {
            let cc = self.entries[0].path.pacer.is_some();
            if id >= self.entries.len() {
                self.entries.resize_with(id + 1, Route::default);
            }
            let r = &mut self.entries[id];
            if r.stats.packets == 0 || counter > r.stats.highest {
                if r.peer.is_some_and(|old| old != addr) {
                    let stats = std::mem::take(&mut r.stats);
                    *r = Route {
                        stats,
                        ..Default::default()
                    };
                }
                if cc {
                    r.path.pacer.get_or_insert_with(Default::default);
                }
                r.peer = Some(addr);
                r.open = true;
            }
        }
        if !self.entries.get(id).is_some_and(|r| r.open) {
            return Err("unopened path".into());
        }
        Ok(())
    }
    pub(super) fn report(&mut self, v: &[u8], now: Instant) {
        if let Some(&id) = v.first()
            && let Some(r) = self.entries.get_mut(id as usize)
        {
            r.report(v, now);
        }
    }
    pub(super) fn pick(&mut self, now: Instant) -> usize {
        if self.entries.len() == 1 {
            return 0;
        }
        self.busy = Some(now);
        let best = self
            .entries
            .iter()
            .filter(|r| r.open && !r.silent(now) && r.path.last_answer.is_some())
            .map(|r| (r.path.loss, r.path.minimum))
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let Some((loss, rtt)) = best else {
            return self
                .entries
                .iter()
                .position(|r| r.open && !r.silent(now))
                .unwrap_or(0);
        };
        let margin = 0.02f64.max(0.25 * loss);
        for r in &mut self.entries {
            let delay = Duration::from_millis(if r.active { 25 } else { 15 });
            let tolerance = if r.active { margin * 2. } else { margin };
            r.active = r.open
                && r.path.last_answer.is_some()
                && !r.silent(now)
                && r.path.loss <= loss + tolerance
                && r.path.minimum <= rtt + delay;
        }
        for _ in 0..self.entries.len() {
            let id = self.turn;
            self.turn = (id + 1) % self.entries.len();
            if self.entries[id].active {
                return id;
            }
        }
        0
    }
}

impl Session {
    pub fn add_path(&mut self, socket: &UdpSocket) -> R<()> {
        self.routes.add(socket)
    }
    pub(super) fn probe_paths(&mut self, sock: &UdpSocket, peer: SocketAddr) -> R<()> {
        if self.routes.entries.len() == 1 {
            return Ok(());
        }
        let now = Instant::now();
        let busy = self
            .routes
            .busy
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(1));
        for id in 0..self.routes.entries.len() {
            if self.routes.entries[id].probe_due(now, busy) {
                self.send_on(id, sock, peer, vec![0x43])?;
            }
        }
        Ok(())
    }
    pub(super) fn send_on(
        &mut self,
        id: usize,
        sock: &UdpSocket,
        peer: SocketAddr,
        mut frame: Vec<u8>,
    ) -> R<()> {
        if self.chain.is_some() {
            return Err("upgrade pending".into());
        }
        let r = &mut self.routes.entries[id];
        r.path.mark(&mut frame);
        let (wire, ctr) = self.tx.seal_counted(id, &frame).map_err(|_| "seal")?;
        let size = wire.len() as u16;
        let send = r
            .socket
            .as_ref()
            .unwrap_or(sock)
            .send_to(&wire, r.peer.unwrap_or(peer));
        if let Err(e) = send {
            if e.raw_os_error() == Some(rustix::io::Errno::MSGSIZE.raw_os_error()) {
                if frame[0] & 63 != 5 {
                    r.reach.too_big(size);
                }
                return Ok(());
            }
            return Err(e.into());
        }
        if self.caps & calibration::PROBED != 0 {
            r.reach.note(ctr, size, &frame);
        }
        if frame[0] & 0x40 != 0 {
            let now = Instant::now();
            if r.silent(now) {
                r.retries = r.retries.saturating_add(1);
            }
            r.waiting.get_or_insert(now);
            r.questions = r.questions.saturating_add(1);
            r.last_question = Some(now);
        }
        if let Some(along) = &mut self.along {
            along.sent(id, ctr);
        }
        self.brief.sent(id, ctr);
        r.path.record(ctr, &wire);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn avoid_silent_and_lossy_paths() {
        let mut routes = Routes::default();
        let t = Instant::now();
        routes.entries.push(Route {
            open: true,
            ..Default::default()
        });
        for r in &mut routes.entries {
            r.path.last_answer = Some(t);
        }
        assert_eq!(routes.pick(t), 0);
        assert_eq!(routes.pick(t), 1);
        routes.entries[0].questions = 3;
        routes.entries[0].waiting = Some(t);
        let later = t + Duration::from_millis(301);
        assert_eq!(routes.pick(later), 1);
        routes.entries[0].waiting = None;
        routes.entries[0].path.loss = 0.1;
        assert_eq!(routes.pick(later), 1);
        routes.entries[0].path.loss = 0.;
        assert_eq!(routes.pick(later), 0);
    }
    #[test]
    fn newer_counter_required_to_move_path() {
        let a = "127.0.0.1:4001".parse().unwrap();
        let b = "127.0.0.1:4002".parse().unwrap();
        let mut routes = Routes::default();
        routes.learn(2, Some(a), 4).unwrap();
        assert!(!routes.entries[1].open);
        routes.entries[2].stats.packets = 1;
        routes.entries[2].stats.highest = 4;
        routes.learn(2, Some(b), 3).unwrap();
        assert_eq!(routes.entries[2].peer, Some(a));
        routes.learn(2, Some(b), 5).unwrap();
        assert_eq!(routes.entries[2].peer, Some(b));
    }
}
