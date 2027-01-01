use super::*;

#[test]
fn feedback_trace() {
    for case in 0..8u64 {
        let mut p = Pacer::default();
        p.resize(1452);
        let start = Instant::now();
        p.start_at(start);
        let mut arrival = 0;
        let mut delivered = 0u64;
        let mut packets = 0u64;
        let mut trip = Duration::ZERO;
        let mut previous = Default::default();
        let mut acks = VecDeque::new();
        for i in 1..=1024u64 {
            let us = 500 * i;
            let now = start + Duration::from_micros(us);
            let waiting = if case == 3 && i % 100 < 40 {
                100
            } else {
                512 * 1024
            };
            p.offer(waiting, now);
            let control = case == 2 && i % 5 == 0;
            let n = if control { 93 } else { 1200 };
            let tag = p.tag(if control { 0 } else { n as usize }, trip, now);
            let cost = match case {
                1 => 590,
                4 => {
                    if i < 256 {
                        740
                    } else {
                        410
                    }
                }
                6 => {
                    if i % 180 < 100 {
                        610
                    } else {
                        300
                    }
                }
                7 => {
                    if i < 200 {
                        355
                    } else {
                        515
                    }
                }
                _ => 400,
            };
            if !(case == 5 && i % 59 == 1) {
                arrival = arrival.max(us) + if control { 31 } else { cost };
                delivered += n;
                packets += 1;
                let back = if case == 7 { 2000 + i % 24 * 20 } else { 0 };
                acks.push_back((arrival + 8000 + back, tag, now, arrival, delivered, packets));
            }
            while acks.front().is_some_and(|x| x.0 <= us) {
                let (due, tag, at, seen, bytes, n) = acks.pop_front().unwrap();
                let mut wire = [0u8; 37];
                for (j, v) in [tag.number, n, bytes, seen + 4000].into_iter().enumerate() {
                    wire[1 + j * 8..9 + j * 8].copy_from_slice(&v.to_be_bytes());
                }
                let when = start + Duration::from_micros(due);
                let sample = when - at;
                trip = if trip.is_zero() {
                    sample
                } else {
                    (trip * 7 + sample) / 8
                };
                p.report(tag, &wire, at, when, sample, None);
                let (mode, round) = p.model.trace_state(&mut previous);
                println!(
                    "ack {case} {} {mode} {round} {} {:.0} {:.0} {} {} {}",
                    tag.number,
                    p.model.window(),
                    p.model.bandwidth(),
                    p.model.rate(trip),
                    p.model.bdp() as usize,
                    p.sent - p.confirmed,
                    p.application_limited()
                );
            }
        }
    }
}

#[test]
fn changing_class_before_feedback_and_restarting_after_feedback() {
    let start = Instant::now();
    let mut p = Pacer::default();
    p.start_at(start);
    let us = Duration::from_micros;
    let first = start + us(400);
    let data = p.tag(1400, Duration::ZERO, first);
    let other = p.tag(1400, Duration::ZERO, first + us(5));
    assert_eq!(other.prior.sent, Some(first));
    let filler = p.tag(0, Duration::ZERO, first + us(10));
    assert_eq!(filler.prior.sent, Some(start));
    let mut wire = [0u8; 37];
    for (j, v) in [1u64, 1, 1400, 8000].into_iter().enumerate() {
        wire[1 + j * 8..9 + j * 8].copy_from_slice(&v.to_be_bytes());
    }
    p.report(data, &wire, first, first + us(9000), us(9000), None);
    let next = p.tag(0, us(9000), first + us(9500));
    assert_eq!(next.prior.sent, Some(first));
    assert!(next.clocked);
    assert_eq!(next.receive_origin, 8_000_000);
}

#[test]
fn return_releases_only_the_reported_prefix_of_a_send_phase() {
    let start = Instant::now();
    let trip = Duration::from_millis(10);
    let mut p = Pacer::default();
    p.start_at(start);
    let mut t = Vec::new();
    for n in 1..=6 {
        t.push(p.tag(1200, Duration::ZERO, start + Duration::from_millis(n)));
    }
    assert_eq!(p.phases.len(), 1);
    for n in [4usize, 6] {
        let mut v = [0; 37];
        let count = n as u64 - 3;
        for (i, x) in [n as u64, count, count * 1200, n as u64 * 1000 + 5000]
            .into_iter()
            .enumerate()
        {
            v[1 + i * 8..9 + i * 8].copy_from_slice(&x.to_be_bytes());
        }
        let tag = t[n - 1];
        if n == 4 {
            p.resume_reports(tag);
        }
        let sent = start + Duration::from_millis(n as u64);
        p.report(tag, &v, sent, sent + trip, trip, None);
        assert_eq!(p.flight(), (1200 * n as u64, 1200 * (6 - n)));
        assert_eq!(p.phases.len(), usize::from(n < 6));
    }
}

#[test]
fn resumed_rate_ignores_overtaken_reports_but_reacts_to_a_real_queue() {
    let start = Instant::now();
    let ms = Duration::from_millis;
    let trip = ms(60);
    let mut p = Pacer::default();
    p.start_at(start);
    p.seed_resume(trip);
    p.resume(Estimate {
        rate: 10e6,
        rtt: trip,
        ..Default::default()
    });
    p.offer(1 << 20, start);
    let sent = [0, 100, 140, 160].map(|t| start + ms(t));
    let tags = sent.map(|at| p.tag(1200, trip, at));
    let report = |p: &mut Pacer, i: usize, seen: u64, returned: u64| {
        let tag = tags[i];
        let mut wire = [0; 37];
        let n = tag.number;
        let (fields, _) = wire[1..33].as_chunks_mut::<8>();
        for (field, value) in fields.iter_mut().zip([n, n, n * 1200, seen * 1000]) {
            *field = value.to_be_bytes();
        }
        let now = start + ms(returned);
        p.report(tag, &wire, sent[i], now, now - sent[i], None);
    };

    // The second report establishes a 30 ms forward delay. The first
    // has already been overtaken and must not raise the trial's worst RTT.
    report(&mut p, 1, 130, 160);
    report(&mut p, 0, 100, 170);
    assert_eq!(p.baseline.number, 2);
    assert_eq!(p.forward_queue, Duration::ZERO);
    report(&mut p, 1, 130, 190);
    assert_eq!(p.flight(), (2400, 2400));
    report(&mut p, 2, 170, 200);
    assert_eq!(p.status(), ResumeStatus::Trial);
    assert!(!p.model.filled());

    // A fresh report now measures 100 ms forward at a low delivery rate.
    report(&mut p, 3, 260, 290);
    assert_eq!(p.forward_queue, ms(70));
    assert_eq!(p.status(), ResumeStatus::Retreated);
    assert!(p.model.filled());
}
