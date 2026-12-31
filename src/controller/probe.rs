//! Seek additional capacity and wait for delivery feedback from after
//! each probe. A trial on a second path can suspend that cycle.
use super::*;

impl Controller {
    pub fn pause_probe(&mut self, until: Option<Instant>) {
        self.still = until;
    }
    pub fn paused(&self, now: Instant) -> bool {
        self.still.is_some_and(|until| now < until)
    }
    pub fn seek(&mut self, now: Instant, grow: bool) {
        if grow {
            if self.bandwidth() == 0. || self.probing_rtt() || self.holding() {
                return;
            }
            if !self.steady() {
                self.filled = true;
                self.enter_bw(now);
            }
            self.gain_delta = 1.;
        } else if !self.steady() || self.phase < 2 || self.assess.is_some() {
            return;
        }
        if !grow {
            self.fruitless = 0;
        }
        self.begin_probe(now, self.last_queue);
    }
    pub fn sought(&self) -> Option<Instant> {
        self.sought
    }
    pub fn knee(&self) -> Option<f64> {
        self.ceiling
    }
    pub(super) fn enter_bw(&mut self, now: Instant) {
        self.mode = Mode::ProbeBw;
        self.phase = 2 + OsRng.next_u32() as usize % 6;
        self.since = Some(now);
        self.assess = None;
        if self.gain_delta == 0. {
            self.gain_delta = 0.25;
        }
        self.open_cycle(false);
        self.trend.peak = Duration::ZERO;
    }
    pub(super) fn begin_probe(&mut self, now: Instant, queue: Duration) {
        self.phase = 0;
        self.since = Some(now);
        self.open_cycle(true);
        self.probe_start = Some(now);
        self.trend.peak = Duration::ZERO;
        self.probe_rate = self.bandwidth();
        self.probe_queue = queue;
    }
    pub(super) fn advance(&mut self, now: Instant, s: &Sample, queue: Duration) {
        if self.assess.is_some_and(|time| s.sent > time) {
            self.assess = None;
            if !self.skip
                && self.ceiling.is_none()
                && self.bandwidth() > self.probe_rate * (1. + self.gain_delta / 2.)
                && queue.max(self.keep()) <= self.probe_queue.max(self.keep())
            {
                self.sought = None;
                self.origin(true);
                self.gain_delta = (self.gain_delta * 2.).min(START - 1.);
                self.begin_probe(now, queue);
                return;
            }
            self.sought = if self.full_cycle() {
                self.probe_start
            } else {
                None
            };
            self.gain_delta = 0.25;
        }
        let elapsed = now.duration_since(self.since.unwrap());
        if self.gain() < 1. {
            let drain = self.down.map_or(self.min_rtt, |d| d.1);
            if elapsed <= drain && s.inflight as f64 > self.bdp().floor() * self.loss_factor() {
                return;
            }
        } else if elapsed <= self.min_rtt {
            return;
        }
        if self.gain() > 1. {
            self.assess = Some(now)
        }
        if self.gain() == 1. {
            self.cruise(elapsed);
        }
        self.phase = (self.phase + 1) % 8;
        self.since = Some(now);
        match self.phase {
            0 => self.begin_probe(now, queue),
            1 if !self.skip => {
                let gain = (1. - self.gain_delta).max(0.25);
                let span = self.min_rtt.as_nanos() as f64 * self.gain_delta / (1. - gain);
                self.down = Some((gain, Duration::from_nanos(span as u64)));
            }
            2 => {
                self.judge_probe();
                if !self.skip {
                    self.drained();
                }
            }
            _ => {}
        }
    }
}

#[test]
fn late_feedback_keeps_the_down_interval_and_records_only_whole_probes() {
    let t = Instant::now();
    let rtt = Duration::from_millis(40);
    for limited in [false, true] {
        let mut c = Controller {
            min_rtt: rtt,
            own: rtt,
            min_at: Some(t),
            filled: true,
            ..Default::default()
        };
        c.record_rate(1e6);
        c.seek(t, true);
        assert_eq!(c.gain(), 2.);
        let origin = c.origin(limited);
        let mut sample = Sample {
            sent: t,
            prior: 0,
            delivered: 0,
            inflight: 200_000,
            rate: 1e6,
            rtt,
            limited,
            bytes: 0,
            missing: 0,
            origin,
            queue: None,
        };
        c.advance(t + rtt + Duration::from_millis(1), &sample, Duration::ZERO);
        assert_eq!(c.gain(), 0.25);
        sample.sent = t + rtt + Duration::from_millis(2);
        c.advance(sample.sent + rtt, &sample, Duration::ZERO);
        assert_eq!(c.sought(), (!limited).then_some(t));
        assert_eq!(c.gain(), 0.25);
        c.advance(t + rtt * 3, &sample, Duration::ZERO);
        assert_eq!(c.gain(), 1.);
    }
}

#[test]
fn probe_clock_trace() {
    for i in 0..256 {
        let start = Instant::now() + Duration::from_secs(3);
        let mut c = Controller {
            min_rtt: Duration::from_millis(40),
            own: Duration::from_millis(40),
            min_at: Some(start),
            filled: true,
            ..Default::default()
        };
        c.record_rate(1e6);
        c.enter_bw(start);
        c.phase = 3;
        if i & 1 != 0 {
            c.gap(Duration::from_millis(3));
        }
        let mut now = start;
        for j in 0..96u64 {
            now += Duration::from_millis([8, 19, 40, 56][i / 64]);
            if j == 0 || j == 55 {
                c.seek(now, i & 2 != 0);
            }
            if j == 34 {
                c.seek(now, false);
            }
            if j == 3 && i & 4 != 0 || j == 61 && i & 8 != 0 {
                c.pause_probe(Some(now + Duration::from_millis(95)));
            }
            let limited = i & 16 != 0 && (j % 21 == 4 || j % 21 == 8);
            let q = Duration::from_millis(if i & 32 != 0 && j > 0 { j % 7 } else { 0 });
            let rtt = Duration::from_millis(40) + q;
            let mut rate = 1e6;
            if j > 2 && j < 19 && i % 3 != 0 {
                rate *= 1.6;
            }
            if j > 10 && j < 19 && i % 5 == 0 {
                rate *= 2.4;
            }
            let origin = c.origin(limited);
            let inflight = if j % 13 < 10 { 200000 } else { 0 };
            c.observe(
                now,
                Sample {
                    sent: now - rtt,
                    prior: j * 40000,
                    delivered: (j + 1) * 40000,
                    inflight,
                    rate,
                    rtt,
                    limited,
                    bytes: 0,
                    missing: 0,
                    origin,
                    queue: Some(q),
                },
            );
            let sought = c
                .sought
                .map_or(0, |at| at.duration_since(start).as_millis());
            println!(
                "probeclock {i} {j} {} {:.3} {:.0} {} {} {sought}",
                c.phase,
                c.gain(),
                c.rate(rtt),
                c.history.current,
                c.window()
            );
        }
    }
}
