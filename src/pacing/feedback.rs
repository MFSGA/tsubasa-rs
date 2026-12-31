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
