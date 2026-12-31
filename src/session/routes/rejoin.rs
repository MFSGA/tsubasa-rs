use super::*;

#[test]
fn outage_trace() {
    let mut r = Route::default();
    let start = Instant::now();
    let mut now = start;
    let (mut number, mut received) = (0u64, 0u64);
    for n in 1..=4096u64 {
        now += Duration::from_micros(3000 + n * 151 % 16384);
        let mut count = 1 + 23 * n % 37;
        let mut lost = count * (n % 17) / 47;
        let mut late = 0;
        if n % 9 == 1 && n > 1 || n % 23 == 0 {
            now += Duration::from_secs(1 + n * 59 % 73);
            if n > 2048 && n % 2 == 0 {
                count = 0;
                lost = 0;
                late = 1;
            } else {
                lost = count - 1;
            }
            r.watch.simulate(
                now - Duration::from_secs(1),
                2,
                2,
                Duration::from_millis(30),
            );
        }
        if n % 34 == 0 {
            r.path.rates.mark(2);
        }
        for _ in 0..count {
            number += 1;
            r.path.record(number, &[0; 1200], true);
        }
        received += count - lost + late;
        let mut v = [0; 37];
        for (idx, value) in [
            number,
            received,
            1200 * received,
            now.duration_since(start).as_micros() as u64,
        ]
        .into_iter()
        .enumerate()
        {
            v[1 + idx * 8..9 + idx * 8].copy_from_slice(&value.to_be_bytes());
        }
        r.report(&v, now, start);
        let rates = &r.path.rates;
        let (own, weight) = rates.selection();
        let (part, samples) = rates.since(2);
        println!(
            "rejoin {n} {:.7} {:.7} {own:.7} {weight:.7} {part:.7} {samples:.7} {} {}",
            rates.loss(),
            rates.samples(),
            r.path.measured_packets,
            r.path.stream_loss.missing
        );
    }
}

#[test]
fn late_return_interrupts_trial_without_another_timing_sample() {
    use crate::controller::{Estimate, ResumeStatus};
    let mut r = Route::default();
    let start = Instant::now();
    let trip = Duration::from_millis(40);
    let pacer = r.path.pacer.get_or_insert_default();
    pacer.resume(Estimate {
        rate: 8e6,
        rtt: trip,
        ..Default::default()
    });
    r.path.record(1, &[0; 1200], true);
    r.path.record(2, &[0; 1200], true);
    let mut v = [0; 37];
    v[1..9].copy_from_slice(&2u64.to_be_bytes());
    v[9..17].copy_from_slice(&1u64.to_be_bytes());
    v[17..25].copy_from_slice(&1200u64.to_be_bytes());
    r.report(&v, start + trip, start);
    let rtt = r.path.srtt;
    let pacer = r.path.pacer.as_mut().unwrap();
    pacer.offer(100000, start + trip);
    assert_eq!(pacer.status(), ResumeStatus::Trial);
    r.path.record(3, &[0; 1200], true);
    let flight = r.path.pacer.as_ref().unwrap().flight();
    let now = start + Duration::from_secs(3);
    r.watch.simulate(now - Duration::from_secs(1), 2, 2, trip);
    assert!(r.silent(now));
    v[9..17].copy_from_slice(&2u64.to_be_bytes());
    v[17..25].copy_from_slice(&2400u64.to_be_bytes());
    r.report(&v, now, start);
    assert!(!r.silent(now));
    assert_eq!(r.path.srtt, rtt);
    let pacer = r.path.pacer.as_ref().unwrap();
    assert_eq!(pacer.status(), ResumeStatus::Retreated);
    assert_eq!(pacer.flight(), flight);
    assert_eq!(r.path.rates.loss(), 0.5);
}
