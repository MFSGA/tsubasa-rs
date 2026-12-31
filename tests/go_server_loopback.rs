//! One-shot test of the ordinary authenticated format, local loopback only.
//! Not a proxy server: accepts one test datagram, echoes it, closes;
//! no destination selection, external bind, persistence, forwarding or disguise.
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use rand_core::{OsRng, RngCore};
use sha2::Sha256;
use std::{
    net::{Ipv4Addr, UdpSocket},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tsubasa_wire_research::{
    Frame, Packet,
    auth::{Receiver, Sender},
    decode, encode,
    keys::derive_psk,
    negotiation::{negotiate, parse_offer, validate_timestamp},
};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;
type R<T> = Result<T, Box<dyn std::error::Error>>;

fn expand(prk: &[u8], label: &[u8], suffix: &[u8]) -> R<Zeroizing<[u8; 32]>> {
    let hk = Hkdf::<Sha256>::from_prk(prk).map_err(|_| "invalid PRK")?;
    let mut info = label.to_vec();
    info.extend_from_slice(suffix);
    let mut key = Zeroizing::new([0; 32]);
    hk.expand(&info, &mut *key).map_err(|_| "expand failed")?;
    Ok(key)
}
fn now() -> R<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn respond_once(sock: &UdpSocket) -> R<()> {
    let psk = derive_psk(b"offline-cross-test-only").map_err(|_| "KDF")?;
    let mut buf = vec![0u8; 4096];
    let (n, peer) = sock.recv_from(&mut buf)?;
    if !peer.ip().is_loopback() || !(128..=280).contains(&n) || buf[..4] != [0, 0, 0, 0] {
        return Err("invalid local test greeting".into());
    }
    let client_public: [u8; 32] = buf[4..36].try_into()?;
    let key = expand(&*psk, b"tsubasa-handshake-v1|", &client_public)?;
    let aead = Aes256Gcm::new_from_slice(&*key).map_err(|_| "key")?;
    let plaintext = aead
        .decrypt(
            Nonce::from_slice(&buf[36..48]),
            Payload {
                msg: &buf[48..n],
                aad: &client_public,
            },
        )
        .map_err(|_| "greeting authentication failed")?;
    if plaintext.len() < 64 {
        return Err("short greeting".into());
    }
    let timestamp = u64::from_be_bytes(plaintext[..8].try_into()?);
    validate_timestamp(timestamp, now()?).map_err(|_| "greeting time")?;
    let offer = parse_offer(&plaintext[8..]).map_err(|_| "greeting fields")?;
    let selected = negotiate(offer, 0).map_err(|_| "unsupported test version")?;
    let secret = StaticSecret::random_from_rng(OsRng);
    let srv_public = PublicKey::from(&secret).to_bytes();
    let shared = secret.diffie_hellman(&PublicKey::from(client_public));
    if !shared.was_contributory() {
        return Err("invalid public key".into());
    }
    let mut random = OsRng;
    let sid = loop {
        let v = random.next_u32();
        if v != 0 {
            break v;
        }
    };
    let mut transcript = Vec::with_capacity(65);
    transcript.extend_from_slice(&client_public);
    transcript.extend_from_slice(&srv_public);
    let response_key = expand(&*psk, b"tsubasa-handshake-v1|", &transcript)?;
    let cipher = Aes256Gcm::new_from_slice(&*response_key).map_err(|_| "key")?;
    transcript.push(selected.version);
    let (prk, _) = Hkdf::<Sha256>::extract(Some(&*psk), shared.as_bytes());
    let c2s = expand(&prk, b"tsubasa key c2s v0|", &transcript)?;
    let s2c = expand(&prk, b"tsubasa key s2c v0|", &transcript)?;
    let mut response_plain = vec![0; 68];
    response_plain[..8].copy_from_slice(&now()?.to_be_bytes());
    response_plain[8..12].copy_from_slice(&sid.to_be_bytes());
    response_plain[12..15].copy_from_slice(&[1, 1, 2]);
    response_plain[15..17].copy_from_slice(&[2, 8]);
    let mut nonce = [0; 12];
    random.fill_bytes(&mut nonce);
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &response_plain,
                aad: &srv_public,
            },
        )
        .map_err(|_| "response encryption")?;
    let mut response = srv_public.to_vec();
    response.extend_from_slice(&nonce);
    response.extend_from_slice(&sealed);
    sock.send_to(&response, peer)?;
    let mut rx = Receiver::new(sid, &c2s).map_err(|_| "receive session")?;
    let mut tx = Sender::new(sid, &s2c).map_err(|_| "send session")?;
    let (n, actual_peer) = sock.recv_from(&mut buf)?;
    if actual_peer != peer {
        return Err("unexpected sender".into());
    }
    let plain = rx.open(&buf[..n]).map_err(|_| "packet authentication")?;
    let packet = decode(&plain)?;
    let Frame::Data { seq, payload } = packet.frame else {
        return Err("expected ordinary data".into());
    };
    if payload != b"synthetic-local-echo" || seq != 7 {
        return Err("unexpected test content".into());
    }
    let reply = encode(&Packet {
        frame: Frame::Data { seq, payload },
        report_requested: false,
        fields: vec![],
    })?;
    let wire = tx.seal(&reply).map_err(|_| "reply encryption")?;
    sock.send_to(&wire, peer)?;
    Ok(())
}

#[test]
#[ignore = "requires pinned official Go client-core local test executable"]
fn official_go_client_core_echo() {
    let executable =
        std::env::var_os("TSUBASA_LOCAL_GO_ORACLE").expect("local test executable path");
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    let mut child = Command::new(executable)
        .arg(port.to_string())
        .spawn()
        .unwrap();
    let result = respond_once(&socket);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    result.unwrap();
    assert!(status.success());
}
