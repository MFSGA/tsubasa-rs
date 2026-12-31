use super::*;

fn budget(rtt: u64, var: u64) -> SendBudget {
    SendBudget {
        window: 16_000,
        bytes_per_second: 1e6,
        overhead: 30,
        srtt: Duration::from_micros(rtt),
        variation: Duration::from_micros(var),
        probing_rtt: false,
    }
}

#[test]
fn probe_trace() {
    let now = Instant::now();
    for i in 0..512u64 {
        let a = budget(i * 6741 % 64000, i * 764 % 12100);
        let b = budget(i * 2419 % 152000, i * 456 % 32000);
        let c = Clock {
            budget: Some(a),
            eliciting: Some(now),
            probes: (i % 11) as u32,
            slow: (i % 4 < 2).then_some(b),
            ..Default::default()
        };
        println!("timeout {i} {}", (c.deadline().unwrap() - now).as_micros());
    }
    for rate in [0, 1, 12, 50, 99, 134, 230, 348, 504, 650, 772] {
        for cut in [1, 2] {
            for critical in [false, true] {
                let mut p = policy::Policy::default();
                p.loss.remember(rate as f64 / 1000.);
                println!("count {rate} {cut} {critical} {}", p.probes(cut, critical));
            }
        }
    }
}

#[test]
fn tunnel_reports_cannot_postpone_a_missing_stream_reply() {
    let t = Instant::now();
    let mut c = Connection::new(7, true);
    let b = budget(13000, 500);
    c.set_send_budget(b).unwrap();
    c.tunnel_flight(0, 0, 0, None);
    let id = c.open("echo").unwrap();
    c.write(id, &[13; 200]).unwrap();
    c.poll_transmit(t).unwrap();
    let first = t + b.probe_timeout();
    for confirmed in 1..10 {
        c.tunnel_flight(0, confirmed, b.window, Some(t));
        assert_eq!(c.clock.deadline(), Some(first));
    }
    // Even a completely full path must allow two probe packets.
    c.clock.ticks[0].next = Some(t + Duration::from_millis(200));
    assert!(c.poll_transmit(first - Duration::from_micros(1)).is_none());
    for _ in 0..2 {
        let p = c.poll_transmit(first).unwrap();
        assert!(matches!(
            wire::parse(&p).unwrap().items.first(),
            Some(Item::Repair(_))
        ));
    }
    assert!(c.poll_transmit(first).is_none());
    assert_eq!(c.clock.deadline(), Some(first + 2 * b.probe_timeout()));
    c.tunnel_flight(0, 80, 0, None);
    assert_eq!(c.clock.deadline(), Some(first + b.probe_timeout()));
    for _ in 0..13 {
        let at = c.clock.deadline().unwrap();
        assert!(c.poll_transmit(at).is_some());
        assert!(c.poll_transmit(at).is_some());
    }
    assert_eq!(c.clock.probes, 10);
}
