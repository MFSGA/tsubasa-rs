use super::*;

#[test]
fn send_trace() {
    for i in 0..512 {
        let mut now = Instant::now();
        let srtt = Duration::from_millis([12, 40, 120, 600][i / 8 % 4]);
        let mut p = Pacer {
            model: Controller::send_case(i % 8, [375000., 1e6, 1.25e6, 3133333.][i / 32 % 4]),
            offered: true,
            ..Default::default()
        };
        p.start_at(now);
        for j in 0..32 {
            let n = [1200, 1200, 67, 983, 1452, 1200, 396, 404][j % 8];
            let step = [3, 127, 2100, 3100, 460, 0, 1700, 9600][(j + i / 128) % 8];
            now += Duration::from_micros(step);
            if matches!(j, 13 | 24) {
                p.confirmed = p.sent;
            }
            if j == 16 && i & 128 != 0 {
                p.model.pause_probe(Some(now + Duration::from_millis(7)));
            }
            p.limited_until = (j / 8 % 2 == i / 256).then_some(p.sent + 1);
            let tag = p.tag(if matches!(j, 3 | 20 | 28) { 0 } else { n }, srtt, now);
            let (phase, active, whole) = p.model.send_class(tag.origin);
            println!(
                "timing {i} {j} {phase} {} {} {active} {whole} {}",
                tag.limited,
                tag.pushed,
                p.model.rate(srtt) as usize
            );
        }
    }
}

#[test]
fn a_control_does_not_shorten_the_gap_between_payloads() {
    let now = Instant::now();
    let trip = Duration::from_millis(40);
    let mut p = Pacer {
        model: Controller::send_case(6, 1e6),
        offered: true,
        ..Default::default()
    };
    p.dry();
    let send = |p: &mut Pacer, n, us| {
        p.tag(n, trip, now + Duration::from_micros(us))
            .origin
            .below_capacity()
    };
    assert!(send(&mut p, 988, 0));
    assert!(!send(&mut p, 988, 1999));
    assert!(send(&mut p, 0, 3998));
    assert!(send(&mut p, 988, 3999));
    p.model.pause_probe(Some(now + Duration::from_millis(10)));
    assert!(!send(&mut p, 988, 7000));
    assert!(send(&mut p, 988, 10000));
}
