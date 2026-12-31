//! Periodic traffic and an unanswered peer have different timers.
//! Incoming traffic cancels reconnect attempts but does not turn off
//! keepalives during a long download.
use super::*;
use rand_core::{OsRng, RngCore};

fn spread(d: Duration) -> Duration {
    if d.is_zero() {
        return d;
    }
    let factor = 0.7 + 0.6 * f64::from(OsRng.next_u32()) / 4294967296.;
    Duration::try_from_secs_f64(d.as_secs_f64() * factor)
        .unwrap_or(Duration::MAX)
        .max(Duration::from_nanos(1))
}

pub(crate) struct Beat {
    nominal: Duration,
    every: Duration,
    again: Duration,
    checked: Instant,
    heard: Instant,
    missed: u8,
}
impl Beat {
    pub(crate) fn new(nominal: Duration, now: Instant) -> Self {
        let every = spread(nominal);
        Self {
            nominal,
            every,
            again: every,
            checked: now,
            heard: now,
            missed: 0,
        }
    }
    pub(crate) fn heard(&mut self, now: Instant) {
        self.missed = 0;
        self.heard = now;
    }
    #[cfg(feature = "transport")]
    pub(crate) fn deadline(&self) -> Option<Instant> {
        (!self.nominal.is_zero()).then(|| self.checked + self.again)
    }
    fn due(&self, now: Instant) -> bool {
        !self.nominal.is_zero() && now.duration_since(self.checked) >= self.again
    }
    pub(crate) fn tick(&mut self, session: &mut Session, socket: &UdpSocket) -> R<()> {
        let now = Instant::now();
        if !self.due(now) {
            return Ok(());
        }
        if self.missed >= 3 {
            return Err("unanswered probes".into());
        }
        let plan = session.keep_open(socket, self.every)?;
        self.again = plan.again;
        if self.missed > 0 || now.duration_since(self.heard) >= self.every {
            // Continuing uploads can suppress the periodic packet forever.
            // Still check a silent peer before restarting the session.
            if plan.sent_on.is_none() {
                session.probe(socket)?;
            }
            self.missed += 1;
            self.again = self.nominal.min(Duration::from_secs(1));
        }
        if plan.sent_on.is_some() {
            self.every = spread(self.nominal);
        }
        self.checked = now;
        Ok(())
    }
}

#[test]
fn receive_does_not_postpone_the_send_clock() {
    let now = Instant::now();
    let sec = Duration::from_secs(1);
    let mut b = Beat::new(sec, now);
    assert!((Duration::from_millis(700)..=Duration::from_millis(1300)).contains(&b.again));
    b.missed = 2;
    b.heard(now + b.again);
    assert_eq!(b.missed, 0);
    assert!(b.due(now + b.again));
    assert!(!Beat::new(Duration::ZERO, now).due(now + sec * 30));
    assert!(spread(Duration::from_nanos(1)) >= Duration::from_nanos(1));
    assert!(spread(Duration::MAX) > sec);
}
