use tsubasa_wire_research::{
    Error, Field, Frame, MAX_PLAINTEXT, Packet, decode, encode, reassembly::Reassembler,
};
#[test]
fn bounded_plaintext() {
    let too_long = vec![0; MAX_PLAINTEXT + 1];
    assert_eq!(decode(&too_long), Err(Error::Length));
    let packet = Packet {
        frame: Frame::Data {
            seq: 1,
            payload: &too_long,
        },
        fields: vec![],
        report_requested: false,
    };
    assert_eq!(encode(&packet), Err(Error::Length));
}
#[test]
fn field_budget() {
    let field = Field {
        tag: 0xfe,
        value: &[],
    };
    let packet = Packet {
        frame: Frame::Empty,
        fields: vec![field; 1025],
        report_requested: false,
    };
    assert_eq!(encode(&packet), Err(Error::ResourceLimit));
    let mut raw = vec![0x80];
    for _ in 0..1025 {
        raw.extend_from_slice(&[0xfe, 0]);
    }
    raw.extend_from_slice(&2050u16.to_be_bytes());
    assert_eq!(decode(&raw), Err(Error::ResourceLimit));
}
#[test]
fn aggregate_reassembly_limit() {
    let mut r = Reassembler::with_budget(512, 20);
    let f = Frame::Fragment {
        message: 1,
        seq: 1,
        offset: 0,
        total: 11,
        payload: b"a",
    };
    assert_eq!(r.push(&f), Err(Error::ResourceLimit));
    let a = Frame::Fragment {
        message: 1,
        seq: 1,
        offset: 0,
        total: 6,
        payload: b"a",
    };
    let b = Frame::Fragment {
        message: 2,
        seq: 2,
        offset: 0,
        total: 6,
        payload: b"b",
    };
    assert_eq!(r.push(&a).unwrap(), None);
    assert_eq!(r.push(&b).unwrap(), None);
    // Old partial must have been evicted; cannot be completed from stale data.
    let tail = Frame::Fragment {
        message: 1,
        seq: 1,
        offset: 1,
        total: 6,
        payload: b"bcdef",
    };
    assert_eq!(r.push(&tail).unwrap(), None);
}
