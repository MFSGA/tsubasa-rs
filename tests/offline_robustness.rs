//! Deterministic offline robustness checks for untrusted input.
use tsubasa_wire_research::{
    Frame, MAX_PLAINTEXT, Packet, decode, encode, reassembly::Reassembler,
};

fn check(bytes: &[u8]) {
    if let Ok(packet) = decode(bytes) {
        let canonical = encode(&packet).expect("decoded packet must be encodable");
        assert!(canonical.len() <= MAX_PLAINTEXT);
        assert_eq!(decode(&canonical).unwrap(), packet);
    }
}

#[test]
fn all_short_inputs_are_handled() {
    check(&[]);
    for a in 0..=u8::MAX {
        check(&[a]);
        for b in 0..=u8::MAX {
            check(&[a, b]);
        }
    }
}

#[test]
fn deterministic_offline_input_corpus() {
    let mut x = 0x5eeda1efu32;
    for len in (0..512).cycle().take(4096) {
        let mut raw = vec![0; len];
        for b in &mut raw {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = x as u8;
        }
        check(&raw);
    }
}

#[test]
fn maximum_ordinary_packet_roundtrip() {
    let payload = vec![0x42; MAX_PLAINTEXT - 7];
    let p = Packet {
        frame: Frame::Data {
            seq: u32::MAX,
            payload: &payload,
        },
        fields: vec![],
        report_requested: false,
    };
    let raw = encode(&p).unwrap();
    assert_eq!(raw.len(), MAX_PLAINTEXT);
    assert_eq!(decode(&raw).unwrap(), p);
}

#[test]
fn reassembly_recovers_after_repeated_local_eviction() {
    let mut r = Reassembler::with_budget(2, 16);
    for id in 0..1_000 {
        let frag = Frame::Fragment {
            message: id,
            seq: u32::from(id),
            offset: 0,
            total: 4,
            payload: b"a",
        };
        assert_eq!(r.push(&frag).unwrap(), None);
    }
    let fresh = Frame::Fragment {
        message: 1001,
        seq: 1001,
        offset: 0,
        total: 4,
        payload: b"test",
    };
    assert_eq!(r.push(&fresh).unwrap(), Some(b"test".to_vec()));
}
