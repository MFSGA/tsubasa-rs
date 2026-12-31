use super::*;

fn run(mut s: Survey, path: impl Fn(usize, u16, u8) -> u8) -> (Option<Sizes>, usize, usize, usize) {
    let (mut sent, mut got) = (0, 0);
    for run in 1..1024 {
        let request = s.request(s.due);
        for spec in request[6..].as_chunks::<3>().0 {
            let n = u16::from_be_bytes([spec[0], spec[1]]);
            sent += usize::from(spec[2]);
            assert!((3..=16).contains(&spec[2]));
            s.record(s.round - 1, n);
            for _ in 0..path(run, n, spec[2]) {
                s.record(s.round, n);
                got += 1;
            }
        }
        match s.advance() {
            Ok(None) => continue,
            Ok(Some(sizes)) => return (Some(sizes), run, sent, got),
            Err(_) => return (None, run, sent, got),
        }
    }
    panic!("unbounded survey")
}

#[test]
fn window_and_ceiling_are_measured_separately() {
    for n in [DEFAULT, 1800] {
        let s = Survey::start(n, Instant::now());
        assert!(s.grid.windows(2).all(|pair| pair[0] < pair[1]));
        let result = run(s, |_, n, count| {
            if n <= 1273 && !(393..=536).contains(&n) {
                count
            } else {
                0
            }
        });
        assert_eq!(
            result.0,
            Some(Sizes {
                low: 393,
                high: 536,
                largest: 1273
            })
        );
    }
    let s = Survey::start(DEFAULT, Instant::now());
    assert_eq!(run(s, |_, _, _| 0).1, 8);
}

#[test]
fn stale_rounds_and_silence_do_not_replace_a_working_profile() {
    let now = Instant::now();
    let sizes = Sizes {
        low: 395,
        high: 536,
        largest: 1273,
    };
    let mut l = Link {
        enabled: true,
        next: Some(now),
        retry: RETRY,
        quiet: RETRY,
        ..Link::default()
    };
    l.declare(sizes, now);
    l.declaration.clear();
    for i in 0..8 {
        let r = l.due(now + i * WAIT).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].1[0], 4);
    }
    let end = now + 8 * WAIT;
    assert!(l.due(end).unwrap().is_empty());
    assert_eq!(l.local, sizes);
    assert!(l.declaration.deadline().is_none());
    assert_eq!(l.deadline(), Some(end + RETRY));
    assert_eq!(l.retry, RETRY * 2);
}

fn received(i: usize, round: usize, n: u16, count: u8) -> u8 {
    let band = (393..=536).contains(&n);
    match i % 12 {
        1 if n > 1273 => 0,
        2 if band => 0,
        3 if band || n > 1273 => 0,
        4 if (304..=403).contains(&n) || (560..=762).contains(&n) || n > 1206 => 0,
        5 if round == 1 && n > 180 || round % 4 == 2 => 0,
        5 => 1,
        6 => 0,
        7 if round > 1 => 0,
        8 if !(191..=983).contains(&n) => 0,
        9 if round % 3 == 1 || n > 1061 => 0,
        9 => (count / 2).max(1),
        10 if (412..=552).contains(&n) => 0,
        10 => 1,
        11 if round % 7 != 1 || n > 365 => 0,
        11 => 1,
        _ => count,
    }
}

#[test]
fn survey_trace() {
    let inputs =
        std::env::var_os("TSUBASA_SURVEY_GRIDS").map(|f| std::fs::read_to_string(f).unwrap());
    for i in 0..60 {
        let max = [1452, 1300, 1384, 2048, 508][i / 12];
        let sizes = if let Some(text) = &inputs {
            let mut row = text.lines().nth(i).unwrap().split_whitespace();
            assert_eq!(row.next(), Some("grid"));
            assert_eq!(row.next().unwrap().parse::<usize>().unwrap(), i);
            assert_eq!(row.next().unwrap().parse::<u16>().unwrap(), max);
            row.map(|s| s.parse::<u16>().unwrap()).collect()
        } else {
            let mut grid = GRID.into_iter().map(|n| n.min(max)).collect::<Vec<_>>();
            grid.dedup();
            grid
        };
        let survey = Survey::with_grid(max, sizes, Instant::now());
        let (result, r, s, g) = run(survey, |r, n, count| received(i, r, n, count));
        assert_eq!(result.is_none(), matches!(i % 12, 6 | 7 | 11));
        let Sizes { low, high, largest } = result.unwrap_or_default();
        println!("survey {i} {low} {high} {largest} {r} {s} {g}");
    }
}
