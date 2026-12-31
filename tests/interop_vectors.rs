//! Independent fixtures for the documented ordinary Wire v2 subset.
use tsubasa_wire_research::{
    auth::{Error, Receiver, Sender},
    fec,
};
#[test]
fn crypto_kit_independent_aes_fixture() {
    // Generated independently by Apple's CryptoKit AES.GCM.seal using
    // a synthetic key (11 repeated 32 times), all-zero nonce, and header as AAD.
    let expected = [
        0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x47, 0xb4, 0x24,
        0x27, 0x94, 0xe5, 0x51, 0x1f, 0xd4, 0xd9, 0x9a, 0x0a, 0x7b, 0x8a, 0xdb, 0xe1, 0x55, 0xb0,
        0x1e,
    ];
    let mut sender = Sender::new(7, &[11; 32]).unwrap();
    assert_eq!(sender.seal(b"one").unwrap(), expected);
    let mut receiver = Receiver::new(7, &[11; 32]).unwrap();
    assert_eq!(receiver.open(&expected).unwrap(), b"one");
    assert_eq!(receiver.open(&expected), Err(Error::Replay));
}
#[test]
fn old_counter_rejected_after_window() {
    let mut sender = Sender::new(7, &[9; 32]).unwrap();
    let mut receiver = Receiver::new(7, &[9; 32]).unwrap();
    let first = sender.seal(b"old").unwrap();
    let mut latest = vec![];
    for _ in 0..8128 {
        latest = sender.seal(b"new").unwrap();
    }
    assert_eq!(receiver.open(&latest).unwrap(), b"new");
    assert_eq!(receiver.open(&first), Err(Error::Replay));
}
#[test]
fn several_erasures_recovered_from_independent_rows() {
    let data = vec![
        fec::symbol(b"first", 10).unwrap(),
        fec::symbol(b"second", 10).unwrap(),
        fec::symbol(b"third", 10).unwrap(),
        fec::symbol(b"fourth", 10).unwrap(),
    ];
    let mut rows = vec![
        (vec![1, 0, 0, 0], data[0].clone()),
        (vec![0, 0, 0, 1], data[3].clone()),
    ];
    for seed in [7, 9, 11, 13] {
        rows.push((
            fec::coefficients(4, seed).unwrap(),
            fec::repair(&data, seed).unwrap(),
        ));
    }
    assert_eq!(fec::recover(4, &rows).unwrap(), data);
}
