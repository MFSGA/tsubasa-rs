use super::*;

#[test]
fn interactive_trace() {
    let now = Instant::now();
    for i in 0..512usize {
        let mut c = Connection::new(22, true);
        let a = c.open("echo.test:7").unwrap();
        c.take_frames(&mut vec![], 1400, false).unwrap();
        c.write(a, &[0; 80]).unwrap();
        let b = c.open("echo.test:7").unwrap();
        let busy = 20_000;
        let light = c.streams.get_mut(&a).unwrap();
        light.lately = [0, 9999, 10000, 13000][i % 4];
        light.answered = [0, 4095, 4096, 6500][(i / 4) % 4];
        c.streams.get_mut(&b).unwrap().lately = busy;
        c.encoder.policy.bdp = 4096;
        c.encoder.policy.compact = (i / 16) % 4 != 3;
        let packed = c.take_frames(&mut vec![], 1400, false).unwrap();
        let reply = packed.class == Class::Interactive;
        let sooner = packed.class != Class::Bulk;
        let trip = Duration::from_micros(1000 + (i as u64 * 1793) % 31000);
        let mut e = Encoder::default();
        let mut source = vec![0; 101];
        c.mtu = 1400;
        let rate = [0., 625000., 16e6, 100e6][(i / 7) % 4];
        if rate > 0. {
            c.set_send_budget(SendBudget {
                window: 65536,
                bytes_per_second: rate,
                overhead: 32,
                srtt: trip,
                variation: Duration::ZERO,
                probing_rtt: false,
            })
            .unwrap();
        }
        e.member(
            1,
            &mut source,
            now,
            1400,
            false,
            Packing {
                interactive_span: c.interactive_span(),
                ..packed
            },
        );
        let wait = e.interactive.map_or(0, |(_, _, at)| (at - now).as_nanos());
        let k = 1 + i % 9;
        let mut block = Block {
            sooner,
            interactive: reply,
            size: if i % 5 == 0 { 512 } else { 513 },
            ..Default::default()
        };
        block.members.resize(k, Default::default());
        println!(
            "interactive {i} {sooner} {reply} {wait} {} {}",
            block.critical(),
            source[101]
        );
    }
}

#[test]
fn reliable_replies_are_retained_and_split_even_after_a_long_pause() {
    let now = Instant::now();
    let mut e = Encoder::default();
    e.policy.compact = true;
    e.policy.passed = 1452;
    e.policy.loss.remember(0.03);
    e.member(1, &mut vec![0; 1200], now, 1452, false, Packing::default());
    e.member(
        2,
        &mut vec![0; 1200],
        now,
        1452,
        false,
        Packing {
            class: Class::Interactive,
            interactive_span: Duration::from_millis(1),
            last: false,
        },
    );
    assert_eq!(e.quiet(), Some(now + Duration::from_millis(1)));
    e.expire(3, now + Duration::from_millis(1), 1452);
    assert_eq!(e.blocks[&1].cut, 0);
    assert_eq!(e.blocks[&2].cut, 2);
    assert_eq!(e.stats.interactive_groups, 1);
    assert_eq!(e.stats.datagram_groups, 0);
    let t = now + Duration::from_secs(2);
    let f = e.parity(3, t, 1452, 2).unwrap();
    assert_eq!(f[0], 30);
    assert_eq!(e.stats.interactive_repairs, 1);
    assert_eq!(e.blocks.len(), 2);
    assert_eq!(e.stats.abandoned_datagrams, 0);
}
#[test]
fn only_the_short_write_uses_a_brief_last() {
    let mut c = Connection::new(32, true);
    c.encoder.policy.compact = true;
    c.encoder.policy.bdp = 8192;
    c.set_send_budget(SendBudget {
        window: 8192,
        bytes_per_second: 1e6,
        overhead: 32,
        srtt: Duration::from_millis(16),
        variation: Duration::ZERO,
        probing_rtt: false,
    })
    .unwrap();
    let small = c.open("echo.test:7").unwrap();
    let bulk = c.open("echo.test:7").unwrap();
    c.take_frames(&mut vec![], 1400, false).unwrap();
    c.write(bulk, &[22; 1400]).unwrap();
    c.write(small, &[11; 1300]).unwrap();
    c.streams.get_mut(&bulk).unwrap().lately = 3000;
    let mut pkt = vec![1, 0];
    let packing = c.take_frames(&mut pkt, 1000, false).unwrap();
    assert_eq!(packing.class, Class::Interactive);
    assert_eq!(pkt[2], 26);
    assert!(packing.last);
    let mut tail = vec![];
    let packed = c.take_frames(&mut tail, 1000, false).unwrap();
    assert_eq!(packed.class, Class::Interactive);
    assert!(tail.len() < 400);
    assert_eq!(c.streams[&bulk].waiting_bytes, 1400);
    c.data(small, 0, &[1], false).unwrap();
    assert_eq!(c.streams[&small].answered, 0);
    let bulk = c.streams.get_mut(&bulk).unwrap();
    bulk.answered = 4096;
    bulk.age(2, 8192);
    assert_eq!(bulk.answered, 4096);
    bulk.waiting_bytes = 0;
    bulk.age(0, 8192);
    bulk.age(2, 8192);
    assert_eq!((bulk.answered, bulk.lately), (3072, 187));
}

#[test]
fn paced_interactive_tail_waits_only_while_there_is_more_to_send() {
    let now = Instant::now();
    let mut e = Encoder::default();
    let span = Duration::from_millis(36);
    let paced = now + Duration::from_millis(4);
    e.member(
        1,
        &mut vec![0; 1200],
        now,
        1400,
        false,
        Packing {
            class: Class::Interactive,
            interactive_span: span,
            last: false,
        },
    );
    assert_eq!(e.quiet(), Some(now + QUIET));
    e.extend_interactive(now + QUIET, paced, span);
    e.expire(2, now + QUIET, 1400);
    assert_eq!(e.quiet(), Some(paced + QUIET));
    e.extend_interactive(now + span, now + span + QUIET, span);
    e.expire(2, now + span, 1400);
    assert_eq!(e.stats.interactive_groups, 1);
}
