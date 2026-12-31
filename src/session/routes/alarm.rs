//! A silent receiver may have lost the very packets that would have
//! triggered its delivery report. Ask explicitly once a report is late.
use super::{Duration, Instant, Path, every::Request};

#[derive(Default)]
pub(super) struct Feedback {
    bytes: u64,
    expected: Option<Instant>,
}

pub(super) fn answer_time(path: &Path) -> Duration {
    (path.srtt + 4 * path.variance).max(Duration::from_millis(20))
}
impl Feedback {
    pub(super) fn pending(&self) -> bool {
        self.expected.is_some()
    }
    pub(super) fn sent(
        &mut self,
        now: Instant,
        last: Option<Instant>,
        period: Duration,
        size: u16,
    ) {
        if period.is_zero() || self.pending() {
            return;
        }
        self.bytes = self.bytes.saturating_add(u64::from(size));
        let elapsed = last.map_or(Duration::MAX, |at| now.duration_since(at));
        if Request::worth(elapsed, period, self.bytes) {
            self.expected = Some(now + period);
        }
    }
    pub(super) fn deadline(&self, path: &Path) -> Option<Instant> {
        Some(self.expected? + answer_time(path))
    }
}

#[cfg(test)]
#[test]
fn alarm_trace() {
    for case in 0..64 {
        let at = Instant::now();
        let mut alarm = Feedback::default();
        let mut path = Path::default();
        let period = Duration::from_micros([0, 1000, 20000, 250000, 500000][case as usize % 5]);
        for i in 0..24 {
            let n = 1 + (i * 113 + case * 203) % 1452;
            let now = at + Duration::from_micros(i * (730 + case * 591));
            if i % 9 == 0 && (i > 0 || case % 3 != 0) {
                path.last_answer = Some(now);
                alarm = Feedback::default();
            }
            alarm.sent(now, path.last_answer, period, n as u16);
            let due = alarm
                .deadline(&path)
                .map_or(-1, |t| t.duration_since(at).as_micros() as i64);
            let mut sample = Path::default();
            sample.srtt = Duration::from_micros((case * 551 + i * 401) % 35000);
            sample.variance = Duration::from_micros((case * 25 + i * 730) % 10000);
            println!(
                "overdue {case} {i} {due} {}",
                answer_time(&sample).as_micros()
            );
        }
    }
}

#[test]
fn single_path_requests_a_report_without_waiting_for_keepalive() {
    let at = Instant::now();
    let ms = Duration::from_millis;
    let mut routes = super::Routes::default();
    let r = &mut routes.entries[0];
    r.path.srtt = ms(32);
    r.path.variance = ms(2);
    r.alarm.sent(at + ms(18), Some(at), ms(20), 3000);
    assert_eq!(routes.next_probe(at + ms(18)), None);
    let r = &mut routes.entries[0];
    r.alarm.sent(at + ms(20), Some(at), ms(20), 200);
    r.alarm.sent(at + ms(25), Some(at), ms(20), 512);
    assert_eq!(routes.next_probe(at + ms(25)), Some(at + ms(80)));
    let r = &mut routes.entries[0];
    r.waiting = Some(at + ms(81));
    r.last_question = r.waiting;
    r.questions = 1;
    assert_eq!(routes.next_probe(at + ms(82)), Some(at + ms(121)));
    let r = &mut routes.entries[0];
    r.open = false;
    assert_eq!(routes.next_probe(at + ms(82)), None);
}
