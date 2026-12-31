//! Brief stripes keep deadline-sensitive datagrams out of the reliable
//! stream history. A lost packet may be reconstructed for up to one second.
use super::*;

pub(crate) const SPAN: Duration = Duration::from_millis(8);
const LIFE: Duration = Duration::from_secs(1);
const HEADER: usize = 22;

pub(super) struct Brief {
    flight: VecDeque<(u64, usize, usize)>,
    bytes: usize,
    pub began: Instant,
    pub crowded: bool,
}

#[derive(Default)]
pub(super) struct Schedule {
    pub open: Option<(u64, Instant)>,
    pub charging: Option<u64>,
    last: Option<Instant>,
    gap: Duration,
    crowded: Option<Instant>,
}

impl Schedule {
    fn end(&mut self, began: Instant, now: Instant) -> Instant {
        let gap = self
            .last
            .replace(now)
            .map_or(SPAN, |at| now.saturating_duration_since(at).min(SPAN));
        self.gap = gap.max(self.gap - self.gap / 16);
        let end = began + SPAN;
        if self.gap >= SPAN || now + self.gap > end {
            return now;
        }
        end.min(now + 2 * self.gap)
    }
}

impl Brief {
    pub(super) fn settle(&mut self, complete: bool, past: impl Fn(usize) -> u64) {
        if complete {
            self.flight.clear();
            self.bytes = 0;
        } else {
            self.flight.retain(|&(pn, lane, n)| {
                if pn < past(lane) {
                    self.bytes -= n;
                    false
                } else {
                    true
                }
            });
        }
    }
}
impl Encoder {
    pub fn account_brief(&mut self, pn: u64, size: usize) {
        if let Some(first) = self.schedule.charging.take()
            && let Some(d) = self.blocks.get_mut(&first).and_then(|b| b.brief.as_mut())
        {
            d.bytes += size;
            d.flight.push_back((pn, self.lane, size));
        }
    }
    pub fn owes_brief(&self) -> bool {
        self.has_brief() && self.blocks.values().any(|b| b.brief.is_some() && b.due > 0)
    }
    pub fn brief_flight(&self, overhead: usize) -> usize {
        if !self.has_brief() {
            return 0;
        }
        self.blocks
            .values()
            .filter_map(|b| b.brief.as_ref())
            .map(|d| d.bytes + d.flight.len() * overhead)
            .sum()
    }
    pub fn has_brief(&self) -> bool {
        self.briefs != 0
    }
    pub fn crowded(&mut self, now: Instant) {
        self.schedule.crowded = Some(now);
    }
    pub fn datagram(
        &mut self,
        pn: u64,
        packet: &mut Vec<u8>,
        now: Instant,
        mtu: usize,
        rtt: Duration,
    ) {
        self.stops[self.lane] = quiet::Stop::Running;
        self.close_interactive(mtu, true);
        if let Some((first, _)) = self.schedule.open
            && self.blocks[&first].lane != self.lane
        {
            self.close_brief(mtu, true);
        }
        let first = self.schedule.open.map_or(pn, |x| x.0);
        let b = self.blocks.entry(first).or_default();
        if b.members.is_empty() {
            self.briefs += 1;
            b.lane = self.lane;
            b.brief = Some(Brief {
                began: now,
                crowded: false,
                bytes: 0,
                flight: VecDeque::new(),
            });
        }
        self.schedule.charging = Some(first);
        let d = b.brief.as_mut().unwrap();
        d.crowded = self
            .schedule
            .crowded
            .is_some_and(|t| now.saturating_duration_since(t) < rtt);
        b.policy = self.policy;
        wire::numbers(packet, &[16, b.members.len() as u64, pn - first]);
        b.size += packet.len();
        b.longest = b.longest.max(packet.len());
        b.members.push((pn, packet.as_slice().into()));
        self.stats.sources += 1;
        self.stats.datagram_sources += 1;
        let end = self.schedule.end(d.began, now);
        self.schedule.open = Some((first, end));
        if end <= now || b.members.len() >= 256 || pn + 1 - first >= 1024 {
            self.close_brief(mtu, true);
        }
    }
    pub(super) fn brief_deadline(&self) -> Option<Instant> {
        if self.briefs == 0 {
            return None;
        }
        let deadline = self
            .blocks
            .values()
            .find_map(|b| b.brief.as_ref().map(|d| d.began + LIFE));
        deadline
            .into_iter()
            .chain(self.schedule.open.map(|s| s.1))
            .min()
    }
    pub(super) fn close_brief(&mut self, mtu: usize, ahead: bool) {
        let Some((first, _)) = self.schedule.open.take() else {
            return;
        };
        let b = self.blocks.get_mut(&first).unwrap();
        let k = b.members.len();
        self.stats.groups += 1;
        self.stats.datagram_groups += 1;
        self.stats.largest_group = self.stats.largest_group.max(k);
        if b.received >= k {
            self.blocks.remove(&first);
            self.briefs -= 1;
            return;
        }
        b.tail = !b.brief.as_ref().unwrap().crowded;
        b.cut = if ahead && b.longest + HEADER <= mtu * 7 / 8 {
            1
        } else {
            2
        };
        if ahead {
            // When granting forward parity, a loss report received
            // while this stripe was still open already accounts for some
            // missing packets and some that have yet to arrive.
            let past = self.far.1.max(self.ways[b.lane]);
            let passed = b.members.partition_point(|(n, _)| *n < past);
            if self.lane == b.lane {
                b.policy = self.policy;
            }
            self.estimates.apply(b);
            b.due = b.policy.brief_budget(
                &Demand {
                    k,
                    cut: b.cut,
                    flying: k - passed,
                    need: passed.saturating_sub(b.received) * b.cut,
                    tail: b.tail,
                    small: b.size <= 512,
                    critical: b.tail,
                },
                self.again,
            );
        }
    }
    pub(super) fn expire_brief(&mut self, pn: u64, now: Instant, mtu: usize) {
        if self
            .schedule
            .open
            .is_some_and(|(first, at)| at <= now || pn - first >= 1024)
        {
            self.close_brief(mtu, true);
        }
        if self.briefs == 0 {
            return;
        }
        self.blocks.retain(|_, b| {
            if let Some(d) = b.brief.as_ref()
                && now.saturating_duration_since(d.began) >= LIFE
            {
                self.briefs -= 1;
                self.stats.abandoned_datagrams += (b.members.len() - b.received) as u64;
                return false;
            }
            true
        });
    }
    pub(super) fn shrink_brief(&mut self, mtu: usize) {
        self.close_brief(mtu, false);
        if self.briefs == 0 {
            return;
        }
        self.blocks.retain(|_, b| {
            if b.brief.is_some() && b.longest.div_ceil(b.cut) + 2 * HEADER > mtu {
                self.briefs -= 1;
                self.stats.abandoned_datagrams += (b.members.len() - b.received) as u64;
                return false;
            }
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_trace() {
        for size in [75, 512, 1300] {
            let mut e = Encoder::default();
            let now = Instant::now();
            let mut packet = vec![1; size + 6];
            e.datagram(1, &mut packet, now, 1400, Duration::from_millis(12));
            e.expire(2, now + Duration::from_millis(9), 1400);
            e.probe(1400);
            let before = e.owed();
            let b = &e.blocks[&1];
            let meta = (b.brief.is_some(), b.cut);
            e.expire(2, now + Duration::from_millis(1100), 1400);
            e.probe(1400);
            println!(
                "lifetime {size} {} {} {before} {}",
                meta.0,
                meta.1,
                e.owed()
            );
        }
        let mut clock = Schedule::default();
        let mut now = Instant::now();
        let mut began = now;
        for i in 0..256 {
            let dt = if i % 67 == 0 { 9300 } else { i * 239 % 1203 };
            now += Duration::from_micros(dt);
            let until = clock.end(began, now);
            println!("quiet {i} {}", (until - now).as_nanos());
            if until <= now {
                began = now;
            }
        }
        for k in [1, 4, 23, 64, 256] {
            for cut in [1, 2] {
                for (share, spells, again) in [
                    (0, 0, 0),
                    (0, 15, 0),
                    (12, 34, 64),
                    (82, 0, 300),
                    (70, 550, 985),
                    (410, 23, 212),
                ] {
                    for i in 0..4 {
                        let critical = i % 2 == 0;
                        let mut p = Policy {
                            spell_loss: spells as f64 / 1000.,
                            ..Default::default()
                        };
                        p.loss.remember(share as f64 / 1000.);
                        let n = p.brief_budget(
                            &Demand {
                                k,
                                cut,
                                flying: k - usize::from(i >= 2),
                                need: if i >= 2 { cut } else { 0 },
                                critical,
                                tail: critical,
                                small: false,
                            },
                            again as f64 / 1000.,
                        );
                        println!("grant {k} {cut} {share} {spells} {again} {i} {n}");
                    }
                }
            }
        }
    }
}
