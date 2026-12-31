use super::*;

#[test]
fn distinguish_mtu_markers_from_data_and_other_probes() {
    for flags in [5, 0x45, 0x85, 0xc5] {
        let frame = [flags, 255, 255, 255, 255, 0, 100];
        assert!(SentFrame::new(&frame).probe);
        assert!(!SentFrame::new(&frame[..4]).probe);
        assert!(!SentFrame::new(&[flags, 255, 255, 255, 0]).probe);
    }
    assert!(!SentFrame::new(&[19, 255, 255, 255, 255]).probe);
}

#[test]
fn reach_trace() {
    let now = Instant::now();
    for c in 0..64 {
        let mut path = Path::default();
        if c % 2 == 1 {
            path.rates.set(100, 50);
        }
        let mut r = Reach::default();
        for step in 0..20 {
            if r.under == 0 {
                r = Default::default();
                r.begin(1452, now);
            }
            let mut cap = [
                508, 527, 629, 774, 1000, 1111, 1273, 1399, 1451, 1452, 934, 1202, 1360, 988, 1219,
                1420,
            ][c / 2 % 16];
            if c >= 32 && step >= 13 {
                cap = 1452;
            }
            let mut map = 0;
            r.tried.clear();
            for j in 0..10 {
                let size = if j == 9 {
                    r.under
                } else {
                    r.under + (r.over - r.under) * j as u16 / 8
                };
                if size <= cap && !(c >= 32 && step % 6 == 1) && (c * 73 + j * 109 + step) % 23 != 0
                {
                    map |= 1 << (9 - j);
                }
                r.tried.push(Trial {
                    counter: j as u64 + 1,
                    size,
                    arrived: false,
                });
            }
            r.mark(10, map);
            r.answer(1452, now, &mut path);
            println!(
                "reach {c} {step} {} {} {} {} {} {} {}",
                r.limit.unwrap_or_default(),
                r.under,
                r.over,
                r.came,
                r.whole,
                r.guesses,
                r.rest.as_millis()
            );
        }
    }
}
fn sweep(r: &mut Reach, now: Instant, first: u64, cap: u16) -> [u8; 53] {
    let frames = r.due(now, 1452, 24);
    assert_eq!(frames.len(), 10);
    assert_eq!(frames[0][0], 5);
    assert_eq!(frames[9][0], 0x45);
    assert_eq!(frames[0].len(), frames[9].len());
    let mut ack = [0; 53];
    ack[1..9].copy_from_slice(&(first + 9).to_be_bytes());
    let mut bitmap = 0_u64;
    for (n, f) in frames.iter().enumerate() {
        let size = (f.len() + 24) as u16;
        assert_eq!(&f[5..7], &size.to_be_bytes());
        r.note(first + n as u64, size, &SentFrame::new(f));
        if size <= cap {
            bitmap |= 1 << (9 - n);
        }
    }
    ack[37..45].copy_from_slice(&bitmap.to_be_bytes());
    ack
}
fn limits() -> Limits {
    Limits {
        current: 1452,
        longest: 1452,
        probed: true,
    }
}

#[test]
fn bitmap_limit_early_replacement_and_recovery() {
    let t = Instant::now();
    let mut r = Reach::default();
    let mut path = Path::default();
    let mut reported = false;
    r.begin(1452, t);
    for k in 0..12 {
        let ack = sweep(&mut r, t, k * 10 + 1, 1273);
        if r.report(&ack, t, &mut path, Signal::default(), limits()) {
            reported = true;
            break;
        }
    }
    assert!(reported);
    assert_eq!(r.measured(), Some(1273));
    assert_eq!(r.deadline(), Some(t + RECHECK));
    let mut next = Reach::default();
    next.inherit(&r, 1452, t);
    assert_eq!(next.measured(), Some(1273));
    let ack = sweep(&mut next, t, 1, 1452);
    assert!(!next.report(&ack, t, &mut path, Signal::default(), limits()));
    assert_eq!(next.measured(), None);
    assert_eq!(next.deadline(), None);
}

#[test]
fn stale_bitmap_retries_and_late_bits_fix_a_provisional_limit() {
    let t = Instant::now();
    let mut r = Reach::default();
    let mut path = Path::default();
    r.begin(1452, t);
    let mut late = sweep(&mut r, t, 1, 1452);
    late[1..9].copy_from_slice(&160_u64.to_be_bytes());
    r.report(&late, t, &mut path, Signal::default(), limits());
    assert_eq!(r.deadline(), Some(t));
    assert_eq!(r.measured(), Some(774));
    let mut ack = sweep(&mut r, t, 161, 1024);
    r.report(&ack, t, &mut path, Signal::default(), limits());
    assert!(r.measured().is_some_and(|n| n > 774 && n <= 1024));
    ack[37..45].copy_from_slice(&1023_u64.to_be_bytes());
    r.report(&ack, t, &mut path, Signal::default(), limits());
    assert_eq!(r.measured(), None);
    assert_eq!(path.lengths.passed, 1452);
}

#[test]
fn silent_link_uses_short_markers_and_backs_off() {
    let mut r = Reach::default();
    r.note(21, 1420, &SentFrame::new(&[0x41]));
    let mut now = r.deadline().unwrap();
    for step in 0..4 {
        let _ = sweep(&mut r, now, 30 + 10 * step, 0);
        assert_eq!(r.under, if step == 0 { 774 } else { FLOOR });
        assert!(r.due(now, 1452, 24).is_empty());
        now += WAIT;
    }
    assert!(r.due(now, 1452, 24).is_empty());
    assert_eq!(r.deadline(), Some(now + RECHECK));
}

// Search different starting limits against the same wire ceiling. Even
// without random loss the integer grid can finish just below that ceiling.
#[test]
fn reach_grid_trace() {
    let now = Instant::now();
    for initial in 1200..=1452 {
        let mut path = Path::default();
        let mut reach = Reach::default();
        reach.begin(initial, now);
        for step in 0..5 {
            let bits = sweep(&mut reach, now, 10 * step + 1, 948);
            let answered = reach.report(&bits, now, &mut path, Signal::default(), limits());
            println!(
                "grid {initial} {step} {} {} {} {}",
                reach.limit(),
                reach.under,
                reach.over,
                answered
            );
            assert!(reach.limit() <= 948);
            if answered {
                assert!(reach.limit() > 948 - STEPS);
                break;
            }
            assert!(step < 4);
        }
    }
}

#[test]
fn a_silent_multihomed_route_is_not_evidence_of_a_packet_size_limit() {
    let mut r = Reach::default();
    r.note(1, 1452, &SentFrame::new(&[15]));
    assert!(r.deadline().is_some());
    r.multipath(true);
    assert!(r.due(Instant::now() + WAIT, 1452, 24).is_empty());
    assert_eq!(r.measured(), None);
    r.too_big(1401);
    r.multipath(true);
    assert!(r.measured().is_some());
    r.multipath(false);
    assert_eq!(r.measured(), None);
    assert!(r.deadline().is_none());
}

#[test]
fn active_trace() {
    let now = Instant::now();
    for n in 0..256u16 {
        let mut limit = 1452;
        let mut mask = 0;
        for id in 0..8 {
            let mut r = Reach::default();
            r.begin(1100 + (id * 83 + n * 17) % 353, now);
            if (n + id) % 3 == 0 {
                r.came = r.under;
            }
            let active = n & (1 << id) != 0;
            r.multipath(active);
            if active {
                limit = limit.min(r.limit());
            }
            if r.measured().is_some() {
                mask |= 1 << id;
            }
        }
        println!("active {n} {mask} {limit}");
    }
}
