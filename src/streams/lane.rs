//! Compare the predicted arrival of a packet and of a whole queued write.
//! Arrival clocks are signed and relative to the same pair of session epochs.
use super::{
    policy::Policy,
    schedule::{Clock, Tick},
    *,
};

#[cfg(test)]
const FIRST: usize = crate::INITIAL_PACKETS * crate::DEFAULT_WIRE as usize;
pub(super) fn initial(mss: usize) -> usize {
    let size = if mss == 0 {
        crate::DEFAULT_WIRE as usize
    } else {
        mss
    };
    crate::INITIAL_PACKETS.saturating_mul(size)
}
pub(super) const INIT: f64 = 2.885;
const SLACK: Duration = Duration::from_millis(2);

fn nanos(d: Duration) -> i64 {
    d.as_nanos().min(i64::MAX as u128) as i64
}

#[derive(Clone, Copy)]
pub(crate) struct View {
    pub id: usize,
    pub budget: SendBudget,
    pub policy: Policy,
    pub bandwidth: f64,
    pub own_loss: f64,
    pub filled: bool,
    pub stale: bool,
    pub steady: bool,
    pub sought: Option<Instant>,
    pub capped: bool,
    pub min_rtt: Duration,
    pub low: i64,
    pub out: i64,
    pub heard: Option<Instant>,
    pub delivered: u64,
    pub receiver_at: u64,
    pub stood: Duration,
    pub queue: Duration,
    pub keep: Duration,
}

impl View {
    // Go's reportsQueue compares the smoothed outbound clock offset with
    // the recent minimum. The latest queue sample is for rate control.
    fn reports_queued(&self) -> bool {
        self.out.saturating_sub(self.low) > nanos(self.budget.srtt / 4)
    }
}

#[derive(Clone, Copy)]
struct Lane<'a> {
    path: View,
    tick: &'a Tick,
}

impl Lane<'_> {
    fn rate(&self) -> f64 {
        let b = self.path.budget;
        let base = initial(self.path.policy.mss).min(b.window) as f64 / b.trip().as_secs_f64();
        self.path.bandwidth.max(base)
    }
    fn duration(&self, bytes: usize) -> i64 {
        (bytes as f64 / self.rate() * 1e9) as i64
    }
    fn finish(&self, bytes: usize) -> i64 {
        let budget = self.path.budget;
        if self.path.filled || budget.srtt.is_zero() {
            return self.duration(bytes);
        }
        let trip = budget.srtt;
        let mut rate = budget.bytes_per_second;
        let mut left = bytes as f64;
        let mut ns = 0_i64;
        while left > rate * trip.as_secs_f64() {
            left -= rate * trip.as_secs_f64();
            ns = ns.saturating_add(nanos(trip));
            rate *= INIT;
        }
        ns.saturating_add((left / rate * 1e9) as i64)
    }
    fn wait_for_report(&self, now: Instant) -> (i64, i64) {
        let Some(first) = self.tick.since() else {
            return (0, 0);
        };
        let b = self.path.budget;
        let elapsed = now.saturating_duration_since(first);
        let expected = b.srtt.saturating_sub(elapsed);
        let late = elapsed.saturating_sub(b.srtt).min(
            self.path
                .heard
                .map_or(Duration::MAX, |t| now.saturating_duration_since(t)),
        );
        (
            nanos(expected),
            nanos(late.saturating_sub((b.variation * 4).max(b.srtt / 4))),
        )
    }
    fn full(&self, bytes: usize, windows: usize) -> bool {
        self.tick.bytes.saturating_add(bytes) > self.path.budget.window.saturating_mul(windows)
    }
    fn arrival(&self, size: usize, windows: usize, now: Instant) -> i64 {
        self.arrival_with(size, windows, now, false)
    }
    fn rested(&self, now: Instant) -> bool {
        let rtt = self.path.budget.srtt;
        self.tick
            .run
            .is_some_and(|t| now.saturating_duration_since(t) < rtt)
            || self
                .tick
                .last
                .is_none_or(|t| now.saturating_duration_since(t) > rtt)
                && self.tick.bytes < initial(self.path.policy.mss) / 8
    }
    fn arrival_with(&self, size: usize, windows: usize, now: Instant, rested: bool) -> i64 {
        if self.path.stale {
            // Delivery times share the peer's arbitrary clock offset.
            // A literal hour can precede a healthy compact report whose
            // time base starts at 2^32 microseconds. Keep the penalty
            // relative to that offset and leave the lane attached.
            return self
                .path
                .low
                .saturating_add(nanos(Duration::from_secs(3600)));
        }
        let (due, mut late) = self.wait_for_report(now);
        if rested {
            late = 0;
        }
        let p = self.path;
        let pacing = self
            .tick
            .next
            .map_or(0, |at| nanos(at.saturating_duration_since(now)));
        let queue = p.out.saturating_sub(p.low);
        let mut wait = late.max(pacing).max(queue);
        if self.full(size, windows) {
            wait = wait.max(due)
        }
        let loss = (nanos(p.budget.srtt) as f64 * p.own_loss) as i64;
        p.low
            .saturating_add(wait)
            .saturating_add(self.duration(size))
            .saturating_add(loss)
    }
    fn conservative(&self, size: usize, windows: usize, now: Instant) -> i64 {
        let t = self.arrival(size, windows, now);
        if !self.path.filled
            && let Some(since) = self.tick.since()
        {
            let left = self.duration(self.tick.bytes) - nanos(now.saturating_duration_since(since));
            return t.saturating_add(left.max(0));
        }
        t
    }
    fn blocked(&self, size: usize, windows: usize, now: Instant) -> bool {
        self.full(size, windows) || self.tick.next.is_some_and(|at| at > now + SLACK)
    }
    fn margin(&self, other: Self) -> i64 {
        nanos((self.path.budget.variation + other.path.budget.variation) / 2)
    }
}

mod copy;
mod search;
pub(crate) use copy::Transmission;
pub(crate) use search::Action;
use search::Search;

#[derive(Default)]
pub(super) struct Picker {
    main: Option<usize>,
    quick: Option<usize>,
    search: Search,
    spread: usize,
    present: u16,
}
fn lane<'a>(clock: &'a Clock, path: &View) -> Lane<'a> {
    Lane {
        path: *path,
        tick: &clock.ticks[path.id],
    }
}
impl Picker {
    fn main(
        &mut self,
        views: &[View],
        clock: &Clock,
        size: usize,
        all: usize,
        now: Instant,
    ) -> View {
        let old = self.main.and_then(|id| views.iter().find(|p| p.id == id));
        let mut best = lane(clock, old.unwrap_or(&views[0]));
        if old.is_none() || best.path.stale || all > initial(best.path.policy.mss) {
            for o in views.iter().map(|p| lane(clock, p)) {
                if o.path.id == best.path.id {
                    continue;
                }
                let base = best.path.low.min(o.path.low);
                let t = o
                    .conservative(size, 1, now)
                    .saturating_sub(base)
                    .saturating_add(o.duration(all));
                let prev = best
                    .arrival_with(
                        size,
                        1,
                        now,
                        self.main == Some(best.path.id) && best.rested(now),
                    )
                    .saturating_sub(base)
                    .saturating_add(best.finish(all));
                if t < prev.saturating_mul(3) / 4 {
                    best = o;
                }
            }
        }
        if self.main != Some(best.path.id) {
            self.search.change(self.main, best.path.id);
            self.main = Some(best.path.id);
        }
        best.path
    }
    fn first(
        &mut self,
        views: &[View],
        clock: &Clock,
        demand: Demand,
        now: Instant,
        alternate: bool,
    ) -> (View, bool) {
        let Demand {
            size,
            all,
            ready: _,
            bulk_repair: _,
            short,
            windows,
            left,
        } = demand;
        let main = lane(
            clock,
            views
                .iter()
                .find(|p| Some(p.id) == self.main)
                .unwrap_or(&views[0]),
        );
        let mut best = main;
        let window = views
            .iter()
            .map(|p| p.budget.window)
            .max()
            .unwrap_or_default();
        if short {
            let q = views
                .iter()
                .find(|p| Some(p.id) == self.quick)
                .unwrap_or(&views[0]);
            best = lane(clock, q);
            for other in views.iter().map(|p| lane(clock, p)) {
                if other
                    .arrival(size, windows, now)
                    .saturating_add(other.margin(best))
                    < best.arrival(size, windows, now)
                {
                    best = other;
                }
            }
            self.quick = Some(best.path.id);
            // Avoid shifting a bulk repair to a fast but unmeasured path.
            if demand.bulk_repair && !best.path.policy.loss.sampled() {
                best = main;
            }
        } else if left <= window {
            let mut soon = main
                .arrival(size, windows, now)
                .saturating_add(main.finish(left));
            for other in views.iter().map(|p| lane(clock, p)) {
                if other.path.id == main.path.id || other.full(left + size, windows) {
                    continue;
                }
                let next = other
                    .conservative(size, windows, now)
                    .saturating_add(other.duration(left))
                    .saturating_add(other.margin(main));
                if next < soon {
                    best = other;
                    soon = next;
                }
            }
        }
        let mut helper = false;
        if alternate && all > 0 && best.blocked(size + best.path.budget.overhead, windows, now) {
            let other = views
                .iter()
                .map(|p| lane(clock, p))
                .filter(|o| {
                    !o.blocked(size, 1, now) && self.eligible(*o, main, best.path.id, demand, now)
                })
                .min_by_key(|p| p.arrival(size, 1, now));
            if let Some(alternative) = other {
                helper = true;
                best = alternative
            }
        }
        (self.search.adjust(best.path, main.path), helper)
    }
    fn eligible(
        &self,
        other: Lane<'_>,
        main: Lane<'_>,
        first: usize,
        d: Demand,
        now: Instant,
    ) -> bool {
        if other.path.stale
            || other.path.id == first
            || d.all == 0
            || d.ready == 0
            || !d.short && first != main.path.id && d.ready == 1
        {
            return false;
        }
        if other.path.id == main.path.id {
            return true;
        }
        let late = main.wait_for_report(now).1 > 0;
        (self.search.uses(other.path.id) || late)
            && other.conservative(d.size, 1, now)
                < main
                    .arrival(d.size, 1, now)
                    .saturating_add(main.finish(d.all))
    }
}

#[derive(Clone, Copy)]
struct Demand {
    size: usize,
    all: usize,
    short: bool,
    bulk_repair: bool,
    ready: usize,
    windows: usize,
    left: usize,
}

impl Connection {
    pub(crate) fn steady_demand(&self, main: &View) -> bool {
        let bytes = self.queued.min(1 << 30);
        lane(&self.clock, main).finish(bytes) > nanos(main.budget.srtt) * 3
    }
    pub(crate) fn path_delivery(&mut self, v: &View, now: Instant) {
        self.delivery(v, now, self.clock.long);
    }
    pub(crate) fn delivery(&mut self, v: &View, now: Instant, long: bool) {
        self.encoder.estimates.update(v.id, v.policy);
        self.clock.long = long;
        let t = &mut self.clock.ticks[v.id];
        let quiet = self.queued == 0
            && t.last
                .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_millis(2));
        let loss = v.policy.loss;
        t.bursts.update(
            burst::Delivery {
                mss: v.policy.mss,
                srtt: v.budget.trip(),
                queue: v.queue,
                bandwidth: v.bandwidth,
                filled: v.filled,
                limited: v.policy.limited,
                packets: loss.total,
                lost: loss.missing,
            },
            now,
            quiet,
        );
    }
    fn drop_lanes(&mut self, mask: u16) {
        if mask == 0 {
            return;
        }
        self.encoder.stats.departed_paths += u64::from(mask.count_ones());
        self.encoder.depart(mask, self.pn + 1);
        self.clock.progress(
            self.encoder.far.1.max(self.encoder.far.2),
            &self.encoder.ways,
        );
        for id in 0..crate::auth::PATHS {
            if mask & (1 << id) == 0 {
                continue;
            }
            self.picker.search.retire(id);
            if self.picker.main == Some(id) {
                self.picker.main = None;
            }
            if self.picker.quick == Some(id) {
                self.picker.quick = None;
            }
            self.clock.ticks[id] = Default::default();
        }
    }
    pub(crate) fn transport_lost(&mut self) {
        let paths = self.picker.present | (1 << self.encoder.lane);
        self.drop_lanes(paths);
    }
    pub(crate) fn prepare_paths(
        &mut self,
        views: &[View],
        count: usize,
        now: Instant,
    ) -> [Option<usize>; crate::auth::PATHS] {
        let here = views.iter().fold(0u16, |mask, v| mask | (1 << v.id));
        self.drop_lanes(self.picker.present & !here);
        self.picker.present = here;
        self.active_bdp = views.iter().map(|v| v.policy.bdp).max().unwrap_or(0);
        self.picker.spread = if count == 0 {
            views.len()
        } else {
            count.min(views.len())
        };
        let queued = self.backlog();
        let m = self.picker.main(views, &self.clock, self.mtu, queued, now);
        self.picker
            .search
            .refresh(views, m, &mut self.clock, count, queued, now);
        // Offer only the work that can actually go on a path. Counting
        // the entire backlog on an idle backup biases its rate samples.
        let long = self.steady_demand(&m);
        self.clock.long = long;
        let mut offers = [None; crate::auth::PATHS];
        if let [only] = views {
            self.remember_single(only.id, false);
            offers[only.id] = Some(if long { 1 << 30 } else { queued });
            return offers;
        }
        let d = self.demand();
        let (first, _) = self.picker.first(views, &self.clock, d, now, false);
        for v in views {
            let l = lane(&self.clock, v);
            offers[v.id] = if first.id == v.id {
                Some(if v.id == m.id {
                    queued
                } else if d.short {
                    queued - self.queued
                } else {
                    d.left
                })
            } else if self
                .picker
                .eligible(l, lane(&self.clock, &m), first.id, d, now)
            {
                Some(self.queued)
            } else if l.tick.bytes > 0 {
                Some(0)
            } else {
                None
            };
        }
        offers
    }
    pub(crate) fn carrying_paths(&self) -> Option<(usize, u16)> {
        let main = self.picker.main?;
        let mut mask = 1 << main;
        let mut others = self.picker.present & !mask;
        while others != 0 {
            let id = others.trailing_zeros() as usize;
            if self.picker.search.helps(id) {
                mask |= 1 << id;
            }
            others &= others - 1;
        }
        Some((main, mask))
    }
    pub(crate) fn path_action(&mut self, id: usize) -> Action {
        self.picker.search.action(id)
    }
    fn demand(&self) -> Demand {
        let id = self.choose().map(|n| self.scheduled[n]);
        let first = id.and_then(|id| self.pending.get(&id));
        let repair = self.encoder.owed() && !self.defer_bulk_repair();
        let short = repair
            || self.moved
            || self.announce
            || first.is_none_or(|q| q.front().is_some_and(|p| p.tag() == 10));
        let left = id
            .and_then(|id| self.streams.get(&id))
            .map_or(0, |s| s.waiting_bytes);
        let windows = if self.prompt_send() { 2 } else { 1 };
        Demand {
            ready: self.scheduled.len(),
            size: self.mtu,
            all: self.queued,
            left,
            short,
            bulk_repair: repair && self.encoder.bulk_owed(),
            windows,
        }
    }
    // Only short work changes the preferred path when there is no
    // alternative. Once remembered, skip ranking the queues until a
    // second route joins or this one is dropped.
    fn remember_single(&mut self, id: usize, probing: bool) {
        if self.picker.quick != Some(id) && (probing || self.demand().short) {
            self.picker.quick = Some(id);
        }
    }
    fn select_path(&mut self, views: &[View], now: Instant) -> (View, bool) {
        let probing = self.clock.forced != 0
            || self.needs_probe() && self.clock.deadline().is_some_and(|at| at <= now);
        if let [only] = views {
            self.remember_single(only.id, probing);
            return (self.picker.search.adjust(*only, *only), false);
        }
        let mut demand = self.demand();
        demand.short |= probing;
        let alternate = !self.moved
            && !self.announce
            && !probing
            && self.behind().is_some()
            && !self.datagram_waits()
            && !self.encoder.owes_brief();
        let (view, helper) = self
            .picker
            .first(views, &self.clock, demand, now, alternate);
        // During a blackout the two estimates may be equally stale.
        // A second probe on the same silent route buys no new evidence.
        // Keep the first ETA choice and spend the second on a different
        // measured path when one is available. No extra packet is sent.
        let view = if self.clock.forced == 1 && view.id == self.clock.first_probe {
            views
                .iter()
                .filter(|o| !o.stale && o.id != self.clock.first_probe)
                .min_by_key(|o| lane(&self.clock, o).arrival(demand.size, demand.windows, now))
                .copied()
                .unwrap_or(view)
        } else {
            view
        };
        (view, helper)
    }
    /// Choose before making a packet so pacing, stripe membership and
    /// tunnel delivery samples all use the same path.
    pub(crate) fn poll_on(
        &mut self,
        views: &[View],
        now: Instant,
        remaining: usize,
        reports: usize,
        declaration: usize,
    ) -> R<Option<Transmission>> {
        let (view, helper) = self.select_path(views, now);
        let avoid = helper.then_some(self.picker.present & !(1 << view.id));
        self.clock.lane = view.id;
        self.clock.slow = views
            .iter()
            .filter(|v| self.clock.ticks[v.id].bytes > 0)
            .map(|v| v.budget)
            .max_by_key(|v| v.srtt + 4 * v.variation);
        self.encoder.lane = view.id;
        self.install_budget(view.budget)?;
        self.set_policy(view.policy);
        self.feedback.repeated.queued = view.reports_queued();
        let before = self.pn;
        let duplicate = !helper
            && remaining > 1
            && views.len() > 1
            && view.policy.compact
            && !self.encoder.owed()
            && (self.waiting() || self.queued > 0 && self.queued <= 4 * self.mtu);
        // Never split an existing symbol or an application datagram for
        // control fields. Constrain only the packing of new stream bytes.
        let mut room = if duplicate { copy::ROOM } else { 0 };
        if self.mtu >= MIN_PACKET + room + declaration {
            room += declaration;
        }
        let Some(data) = self.poll_reserved(now, room, reports, avoid) else {
            if self.queued > 0 {
                for other in views {
                    if self.picker.search.uses(other.id) || self.picker.main == Some(other.id) {
                        let tick = &self.clock.ticks[other.id];
                        if let Some(depart) = tick.next
                            && depart > now + SLACK
                            && tick.bytes + self.mtu <= other.budget.window
                        {
                            let at = depart - SLACK / 2;
                            self.clock.wake = Some(self.clock.wake.map_or(at, |d| d.min(at)));
                        }
                    }
                }
            }
            return Ok(None);
        };
        if helper && before != self.pn {
            if self.sent.contains_key(&self.pn) {
                self.encoder.stats.helper_sources += 1;
            } else if wire::carries(&data) {
                self.encoder.stats.helper_repairs += 1;
            }
        }
        if before != self.pn
            && let Some(main) = views.iter().find(|p| Some(p.id) == self.picker.main)
        {
            self.picker.search.charge(
                main,
                view.id,
                data.len() + view.budget.overhead,
                &mut self.clock,
                now,
            );
        }
        let copies = if duplicate && before != self.pn && self.sent.contains_key(&self.pn) {
            let count = remaining.min(self.picker.spread.max(2)) - 1;
            self.copies(views, view, &data, count, now)?
        } else {
            vec![]
        };
        Ok(Some(Transmission {
            id: view.id,
            data,
            copies,
        }))
    }
}

#[cfg(test)]
fn example(id: usize) -> View {
    View {
        stale: false,
        id,
        budget: SendBudget {
            window: 46464,
            bytes_per_second: 2e6,
            overhead: 31,
            srtt: Duration::from_millis(25),
            variation: Duration::from_millis(2),
            probing_rtt: false,
        },
        policy: Default::default(),
        bandwidth: 3e6,
        own_loss: 0.,
        filled: true,
        steady: true,
        sought: None,
        capped: false,
        min_rtt: Duration::from_millis(25),
        low: 10000000,
        out: 10000000,
        heard: None,
        delivered: 0,
        receiver_at: 0,
        stood: Duration::ZERO,
        queue: Duration::ZERO,
        keep: Duration::ZERO,
    }
}

#[test]
fn lane_trace() {
    let now = Instant::now();
    for i in 0_usize..192 {
        let mut v = example(0);
        v.policy.mss = [1452, 508, 948, 1273, 2048][i % 5];
        v.bandwidth = [0., 1.5e6, 14e6][i % 3];
        v.budget.window = if i.is_multiple_of(2) { 20000 } else { 100000 };
        v.budget.srtt = Duration::from_millis([0, 10, 100, 270][i / 2 % 4]);
        v.filled = i.is_multiple_of(5);
        v.low = ((i % 8) as i64 - 3) * 1_000_000;
        v.out = v.low + (i % 4) as i64 * 1_000_000;
        v.own_loss = (i % 5) as f64 * 0.05;
        let mut c = Clock {
            budget: Some(v.budget),
            ..Default::default()
        };
        let elapsed = Duration::from_millis((i % 23) as u64 * 4);
        if !i.is_multiple_of(7) {
            c.charge(
                1,
                22000 - v.budget.overhead,
                0,
                0,
                now - elapsed,
                schedule::Kind::Other,
            );
        }
        c.ticks[0].next = Some(now + Duration::from_millis((i % 3) as u64));
        v.heard = Some(now - Duration::from_millis((i % 21) as u64));
        let l = lane(&c, &v);
        println!(
            "lane {i} {:.0} {} {} {} {}",
            l.rate(),
            l.duration(1200),
            l.arrival(1200, 1, now),
            l.conservative(1200, 1, now),
            l.finish(2 << 20)
        );
    }
}

#[test]
fn report_queue_trace() {
    let mut v = example(0);
    for i in 0..64_u64 {
        v.budget.srtt = Duration::from_nanos(i * i * 76_543);
        v.low = (i as i64 - 32) * 10_000_000;
        for delta in [-1, 0, 1] {
            v.out = v.low + nanos(v.budget.srtt / 4) + delta;
            // An isolated spike and a low sample after a sustained queue
            // must not override the smoothed measurement.
            v.queue = if delta > 0 {
                Duration::ZERO
            } else {
                Duration::from_secs(1)
            };
            assert_eq!(v.reports_queued(), delta > 0);
            println!("reports {i} {delta} {}", v.reports_queued());
        }
    }
}

#[test]
fn a_full_lane_does_not_charge_another_lanes_window() {
    let now = Instant::now();
    let mut c = Clock {
        budget: Some(example(0).budget),
        ..Default::default()
    };
    c.charge(1, FIRST - 31, 0, 0, now, schedule::Kind::Other);
    assert!(!c.open(now, 1100, schedule::Service::Ordinary));
    c.lane = 1;
    assert!(c.open(now, 1100, schedule::Service::Ordinary));
    c.charge(2, 1000, 0, 0, now, schedule::Kind::Other);
    let mut ways = [0; crate::auth::PATHS];
    ways[1] = 3;
    c.progress(1, &ways);
    assert_eq!(c.ticks[1].bytes, 0);
    assert_eq!(c.ticks[0].bytes, FIRST);
    c.progress(3, &ways);
    assert!(!c.in_flight());
}

#[test]
fn reports_do_not_free_another_tunnels_window() {
    let now = Instant::now();
    let mut conn = Connection::new(1, true);
    let b = example(0).budget;
    conn.set_send_budget(b).unwrap();
    conn.tunnel_flight(0, 0, b.window, Some(now));
    conn.tunnel_flight(1, 0, 500, Some(now));
    conn.clock.progress(42, &[42; crate::auth::PATHS]);
    conn.tunnel_flight(1, 500, 0, None);
    assert!(!conn.clock.open(now, 1100, schedule::Service::Ordinary));
    assert_eq!(conn.clock.ticks[0].since(), Some(now));
    assert_eq!(conn.clock.ticks[1].since(), None);
    conn.tunnel_flight(0, b.window as u64, 0, None);
    assert!(conn.clock.open(now, 1100, schedule::Service::Ordinary));
    conn.set_send_budget(b).unwrap();
    conn.clock.charge(42, 900, 0, 0, now, schedule::Kind::Other);
    conn.clock.progress(43, &Default::default());
    assert!(!conn.clock.in_flight());
}

#[test]
fn idle_backup_is_not_offered_primary_backlog() {
    let now = Instant::now();
    let mut conn = Connection::new(1, true);
    let id = conn.open("echo").unwrap();
    conn.write(id, &[5; 32000]).unwrap();
    let mut views = [example(0), example(1)];
    views[1].out = 200_000_000;
    views[1].low = views[1].out;
    let offers = conn.prepare_paths(&views, 1, now);
    assert_eq!(offers[0], Some(conn.backlog()));
    assert_eq!(offers[1], None);
    conn.tunnel_flight(1, 0, 1400, Some(now));
    let offers = conn.prepare_paths(&views, 1, now);
    assert_eq!(offers[1], Some(0));
}

#[test]
fn path_reports_share_the_packet_but_are_charged_outside_the_stream() {
    let t = Instant::now();
    for reserved in [21, 41, 72, 172] {
        let mut c = Connection::new(11, true);
        c.set_packet_limit(1120).unwrap();
        let id = c.open("echo").unwrap();
        c.write(id, &[1; 5000]).unwrap();
        let views = [example(0)];
        c.prepare_paths(&views, 1, t);
        c.feedback.received(t, true, true);
        let tx = c.poll_on(&views, t, 2, reserved, 0).unwrap().unwrap();
        assert_eq!(tx.data[0], 0);
        assert!(tx.data.len() + reserved <= 1120);
        assert!(wire::carries(&tx.data));
        assert_eq!(c.unsettled_bytes(), tx.data.len());
        assert_eq!(
            c.clock.ticks[0].bytes,
            tx.data.len() + reserved + views[0].budget.overhead
        );
    }
}

#[test]
fn choice_trace() {
    let now = Instant::now();
    let ms = Duration::from_millis;
    for i in 0..1024usize {
        let n = 1 + i * 353 % 70000;
        let mut clock = Clock::default();
        let mut picker = Picker {
            main: Some(0),
            ..Default::default()
        };
        let mut views = [example(0), example(1), example(2)];
        for (j, v) in views.iter_mut().enumerate() {
            if j != 0 {
                picker.search.allow_helper(j);
            }
            v.budget.window = 26000 + j * 4000;
            v.budget.srtt = ms((12 + j * 7) as u64);
            v.budget.variation = ms(((i + 3 * j) % 5) as u64);
            v.bandwidth = 1e6 + ((i * 43 + 129 * j) % 665) as f64 * 1e4;
            v.filled = i % 4 != 0;
            v.low = (((i * 7 + j * 3) % 17) as i64 - 5) * 1_000_000;
            v.out = v.low + ((i + j * 7) % 11) as i64 * 1_000_000;
            v.own_loss = ((i + j) % 5) as f64 / 100.;
            clock.ticks[j].bytes = (i * 257 + j * 4571) % 41000;
            clock.ticks[j].next = Some(now + ms(((i + 3 * j) % 8) as u64));
        }
        let two = i % 3 > 0;
        let d = Demand {
            size: 1400,
            left: n,
            ready: if two { 2 } else { 1 },
            all: n + if two { 56000 } else { 0 },
            windows: if two && n <= 5600 { 2 } else { 1 },
            short: false,
            bulk_repair: false,
        };
        let m = picker.main(&views, &clock, 1400, d.all, now);
        let (first, _) = picker.first(&views, &clock, d, now, false);
        let (best, behind) = picker.first(&views, &clock, d, now, true);
        println!("pick {i} {} {} {} {behind}", m.id, first.id, best.id);
    }
}

#[test]
fn helper_takes_bulk_bytes_and_leaves_control_and_short_work_for_first() {
    let mut c = Connection::new(9, true);
    let bulk = c.open("bulk").unwrap();
    c.write(bulk, &[5; 12000]).unwrap();
    let short = c.open("reply").unwrap();
    c.write(short, &[3; 320]).unwrap();
    c.streams.get_mut(&bulk).unwrap().lately = 12000;
    let t = Instant::now();
    let mut views = [example(0), example(1)];
    views[1].low += 11_000_000;
    views[1].out = views[1].low;
    c.prepare_paths(&views, 2, t);
    c.picker.search.allow_helper(1);
    c.clock.ticks[0].next = Some(t + Duration::from_millis(8));
    c.feedback.received(t, true, true);
    let before = c.streams[&short].waiting_bytes;
    let tx = c.poll_on(&views, t, 2, 21, 0).unwrap().unwrap();
    assert_eq!(tx.id, 1);
    assert!(tx.copies.is_empty());
    assert_eq!(c.feedback.due, Some(t));
    assert_ne!(tx.data[0], 0);
    assert_eq!(c.streams[&short].waiting_bytes, before);
    assert!(c.streams[&bulk].waiting_bytes < 12000);
    assert_eq!(c.encoder.stats.interactive_sources, 0);
    assert_eq!(c.encoder.stats.helper_sources, 1);
}

#[test]
fn after_a_rest_the_remote_clock_does_not_promote_a_stale_lane() {
    let now = Instant::now();
    let clock = Clock::default();
    for epoch_us in [0_i64, 1 << 32, -(1 << 32), 1 << 46] {
        let mut pair = [example(0), example(1)];
        for v in &mut pair {
            v.low = epoch_us * 1000;
            v.out = v.low;
        }
        pair[0].stale = true;
        let mut picker = Picker {
            main: Some(0),
            quick: Some(0),
            ..Default::default()
        };
        assert_eq!(picker.main(&pair, &clock, 1100, 1024, now).id, 1);
        for short in [false, true] {
            let d = Demand {
                short,
                size: 1100,
                all: 1024,
                windows: 1,
                left: 1024,
                ready: 1,
                bulk_repair: false,
            };
            assert_eq!(picker.first(&pair, &clock, d, now, true).0.id, 1);
        }
    }
}

#[test]
fn probe_pair_uses_distinct_current_paths_without_waiting_for_window_space() {
    let now = Instant::now();
    for stale in [false, true] {
        let mut a = example(0);
        let mut b = example(1);
        b.stale = stale;
        b.low += 1_000_000_000;
        b.out = b.low;
        let mut c = Connection::new(9, true);
        c.set_send_budget(a.budget).unwrap();
        let id = c.open("echo").unwrap();
        c.write(id, &[42; 70]).unwrap();
        c.poll_transmit(now).unwrap();
        let due = c.clock.deadline().unwrap();
        a.heard = Some(now);
        b.heard = Some(now);
        for path in [a, b] {
            c.tunnel_flight(path.id, 0, path.budget.window, Some(now));
        }
        c.prepare_paths(&[a, b], 0, due);
        assert_eq!(c.poll_on(&[a, b], due, 2, 0, 0).unwrap().unwrap().id, 0);
        assert_eq!(c.clock.forced, 1);
        // A pure report in between does not change the first probe.
        c.clock.lane = 1;
        c.clock.charge(0, 32, 0, 0, due, schedule::Kind::Other);
        assert_eq!(
            c.poll_on(&[a, b], due, 1, 0, 0).unwrap().unwrap().id,
            usize::from(!stale)
        );
        assert_eq!(c.clock.forced, 0);
    }
}
