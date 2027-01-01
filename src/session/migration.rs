//! Keep an authenticated stream token alive across a fresh handshake with the
//! same peer. The host owns sockets and maps an identity to each connection.
use super::*;
use crate::streams::Connection;
use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

const PLACE: u8 = 0x16;
const GRACE: Duration = Duration::from_secs(2);
const MAX_OLD: usize = 8;

// In addition to the declaration's ordinary retries, the relay sends
// a fresh proof on the replacement transport at both grace-period offsets.
const REMIND: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(150),
    Duration::from_millis(600),
];

#[derive(Default)]
pub(super) struct Notice {
    pub(super) declaration: declaration::Declaration,
    reminders: Option<(Instant, usize)>,
    received: Option<(u16, Vec<u8>)>,
}

impl Notice {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.declaration
            .deadline()
            .into_iter()
            .chain(self.reminders.map(|(start, i)| start + REMIND[i]))
            .min()
    }
    fn stop(&mut self) {
        self.reminders = None;
        self.declaration.clear();
    }
    pub(super) fn observe(&mut self, f: &crate::Field<'_>, seen: &mut BTreeMap<u8, u16>) {
        if f.tag != PLACE || f.value.len() < 2 + 24 + 6 {
            return;
        }
        let ver = u16::from_be_bytes([f.value[0], f.value[1]]);
        if self
            .received
            .as_ref()
            .is_none_or(|(old, _)| ver.wrapping_sub(*old) as i16 > 0)
        {
            self.received = Some((ver, f.value[2..].to_vec()));
        }
        seen.insert(PLACE, self.received.as_ref().unwrap().0);
    }
}

impl Session {
    /// Session ID named by the peer's authenticated PLACE field. The hint
    /// alone does not validate a move. Call StreamPeer::replace to verify it.
    pub fn replaces(&self) -> Option<u32> {
        let p = &self.migration.received.as_ref()?.1;
        Some(u32::from_be_bytes(p.get(..4)?.try_into().ok()?))
    }
    fn start_move(&mut self, old: &mut Session, now: Instant) -> R<()> {
        self.prove_move(old, now)?;
        self.migration.reminders = Some((now, 0));
        Ok(())
    }
    fn prove_move(&mut self, old: &mut Session, now: Instant) -> R<()> {
        let mut frame = vec![3, 1];
        frame.extend(self.id.to_be_bytes());
        let proof = old.tx.seal(&frame).map_err(|_| "cannot seal move")?;
        if !self.migration.declaration.publish(PLACE, &proof, now) {
            return Err("cannot declare session move".into());
        }
        Ok(())
    }
    fn verify_move(&self, old: &mut Session) -> R<()> {
        let (_, proof) = self
            .migration
            .received
            .as_ref()
            .ok_or("missing session move")?;
        let inner = old.rx.open(proof).map_err(|_| "invalid session move")?;
        match decode(&inner)?.frame {
            Frame::Other {
                kind: 3,
                body: [1, a, b, c, d, ..],
            } if [*a, *b, *c, *d] == self.id.to_be_bytes() => Ok(()),
            _ => Err("move does not name this session".into()),
        }
    }
}

/// One stream token, its current session and a short receive-only grace
/// period on old sessions. K identifies the configured remote service on a
/// client and the authenticated user/key on a server. Never use an untrusted
/// address or the token as the sole identity.
pub struct StreamPeer<K> {
    identity: K,
    connection: Connection,
    live: Session,
    retired: VecDeque<(Instant, Session)>,
}

impl<K: Eq> StreamPeer<K> {
    pub fn new(identity: K, mut session: Session, token: u32) -> R<Self> {
        if !session.streams_available() {
            return Err("missing Streams capability".into());
        }
        let mut connection = Connection::new(token, session.initiator);
        connection.follow_limit(session.stream_payload_limit_for(token))?;
        session.enable_cc();
        session.update_stream(&mut connection)?;
        Ok(Self {
            identity,
            connection,
            live: session,
            retired: VecDeque::new(),
        })
    }
    pub fn connection(&mut self) -> &mut Connection {
        &mut self.connection
    }
    #[cfg(feature = "transport")]
    pub(crate) fn session_mut(&mut self) -> &mut Session {
        &mut self.live
    }
    pub fn session(&self) -> &Session {
        &self.live
    }
    /// Attach a new path to the live transport. Keep reading its socket.
    pub fn add_path(&mut self, socket: &UdpSocket) -> R<()> {
        self.live.add_path(socket)
    }
    /// Update the live sender's active-path cap.
    pub fn limit_paths(&mut self, count: usize) -> R<()> {
        self.live.limit_paths(count)
    }
    /// Ask the peer to change its cap on this session.
    pub fn request_peer_path_limit(&mut self, count: usize) -> R<()> {
        self.live.request_peer_path_limit(count)
    }
    pub fn next_send(&self) -> Option<Instant> {
        self.live
            .next_send()
            .into_iter()
            .chain(self.connection.next_send())
            .chain(self.retired.front().map(|(at, _)| *at))
            .min()
    }
    pub fn accepts(&self, id: u32, now: Instant) -> bool {
        self.live.id == id
            || self
                .retired
                .iter()
                .any(|(at, old)| now < *at && old.id == id)
    }
    /// Replace only after a successful new handshake. On every validation
    /// error the original transport remains live. A responder must have
    /// received the peer's PLACE field on the new session first.
    pub fn replace(&mut self, identity: &K, next: Session, now: Instant) -> R<()> {
        self.move_session(identity, next, now, false)
    }
    /// Use when the transport being replaced can no longer deliver its
    /// packets. Apply the same authenticated handover checks as `replace`
    /// before scheduling recovery of all outstanding stripe members.
    pub fn replace_after_outage(&mut self, identity: &K, next: Session, now: Instant) -> R<()> {
        self.move_session(identity, next, now, true)
    }
    fn move_session(&mut self, identity: &K, mut next: Session, now: Instant, lost: bool) -> R<()> {
        let old = &mut self.live;
        if *identity != self.identity
            || old.initiator != next.initiator
            || !next.streams_available()
            || old.separate_datagrams() != next.separate_datagrams()
            || next.started <= old.started
            || next.id == old.id
            || next.closed()
        {
            return Err("incompatible stream replacement".into());
        }
        next.inherit_path_limits(old)?;
        next.inherit_reach(old, now);
        self.connection.check_move(
            next.stream_payload_limit_for(self.connection.token()),
            next.repair_limit(),
        )?;
        if next.initiator {
            next.start_move(old, now)?;
        } else {
            next.verify_move(old)?;
        }
        next.enable_cc();
        if let Some(best) = old
            .routes
            .entries
            .iter()
            .filter_map(|entry| {
                entry
                    .path
                    .pacer
                    .as_ref()?
                    .estimate(entry.path.stream_loss.share)
            })
            .max_by(|a, b| a.rate.total_cmp(&b.rate))
        {
            let first = &mut next.routes.entries[0].path;
            first.pacer.as_mut().unwrap().resume(best);
            first.stream_loss.remember(best.observed);
        }
        self.connection
            .follow_limit(next.stream_payload_limit_for(self.connection.token()))?;
        if lost {
            self.connection.transport_lost();
        }
        self.connection.negotiated_last(next.caps & LAST != 0);
        self.connection.moved(now);
        let retired = std::mem::replace(&mut self.live, next);
        self.retired.push_back((now + GRACE, retired));
        self.retire(now);
        Ok(())
    }

    fn retire(&mut self, now: Instant) {
        while self.retired.len() > MAX_OLD || self.retired.front().is_some_and(|(at, _)| now >= *at)
        {
            self.retired.pop_front();
        }
        if self.retired.is_empty() {
            self.live.migration.stop();
        }
    }

    fn announce_move(&mut self, sock: &UdpSocket, peer: SocketAddr, now: Instant) -> R<()> {
        let Some((started, index)) = self.live.migration.reminders else {
            return Ok(());
        };
        if now < started + REMIND[index] {
            return Ok(());
        }
        // Only the immediate predecessor authorizes this handover. Older
        // sockets can still deliver in-flight data but never supersede it.
        let Some((until, old)) = self.retired.back_mut() else {
            self.live.migration.stop();
            return Ok(());
        };
        if now >= *until {
            self.live.migration.stop();
            return Ok(());
        }
        let next = REMIND.partition_point(|&delay| started + delay <= now);
        if index > 0 {
            self.live.prove_move(old, now)?;
        }
        self.live.transmit(sock, peer, vec![0x43])?;
        self.live.migration.reminders = (next < REMIND.len()).then_some((started, next));
        Ok(())
    }

    /// Consume packets queued during negotiation or a switch.
    pub fn dispatch(&mut self, now: Instant) -> R<()> {
        Self::drain(&mut self.live, &mut self.connection, false, now)
    }
    fn drain(session: &mut Session, conn: &mut Connection, late: bool, now: Instant) -> R<()> {
        while let Some((token, path, p)) = session.take_stream_packet_on() {
            if token != conn.token() {
                return Err("unexpected token on dedicated stream session".into());
            }
            if late {
                conn.receive_late(&p, now)?;
            } else {
                conn.receive_on(path, &p, now)?;
            }
        }
        Ok(())
    }

    /// The host may continue reading previous sockets until accepts is false.
    /// Receiving late data never selects an old session for subsequent writes.
    pub fn receive(&mut self, wire: &[u8], from: SocketAddr, now: Instant) -> R<()> {
        self.receive_packet(Input::Shared(wire), from, now)
    }
    pub(crate) fn receive_packet(
        &mut self,
        wire: Input<'_>,
        from: SocketAddr,
        now: Instant,
    ) -> R<()> {
        self.retire(now);
        let id = u32::from_be_bytes(wire.as_ref().get(..4).ok_or("short packet")?.try_into()?);
        let late = self.live.id != id;
        let session = if late {
            &mut self
                .retired
                .iter_mut()
                .find(|(_, s)| s.id == id)
                .ok_or("inactive session")?
                .1
        } else {
            &mut self.live
        };
        for data in session.receive_view(wire, Some(from))?.messages() {
            if session.separate_datagrams() {
                self.connection.receive_datagram_packet(data)?;
            }
        }
        Self::drain(session, &mut self.connection, late, now)
    }

    /// Write only through the active session. Limit each turn so a busy
    /// stream cannot indefinitely delay servicing other sockets.
    pub fn flush(&mut self, socket: &UdpSocket, peer: SocketAddr) -> R<usize> {
        let now = Instant::now();
        self.retire(now);
        self.announce_move(socket, peer, now)?;
        self.live.flush(socket, peer)?;
        self.live.answer(socket, peer)?;
        self.live.flush_stream(socket, peer, &mut self.connection)
    }
}

#[cfg(test)]
pub(super) fn streams_pair() -> (Session, Session) {
    handshake_pair(false)
}

#[cfg(test)]
pub(crate) fn handshake_pair(packets: bool) -> (Session, Session) {
    let a = UdpSocket::bind("127.0.0.1:0").unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").unwrap();
    a.connect(b.local_addr().unwrap()).unwrap();
    b.connect(a.local_addr().unwrap()).unwrap();
    b.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let worker = std::thread::spawn(move || {
        let mut hs = if packets {
            HybridResponder::with_stream_datagrams(true)
        } else {
            HybridResponder::with_streams()
        };
        let mut buf = [0; 601];
        loop {
            let n = b.recv(&mut buf).unwrap();
            let (replies, peer) = hs
                .receive(b.peer_addr().unwrap().ip(), &buf[..n], &[9; 32], false)
                .unwrap();
            for p in replies {
                b.send(&p).unwrap();
            }
            if let Some(link) = peer {
                // The initiator transmits redundant pieces before reading
                // any reply. Retain its peer until that flight has finished.
                return (link, b);
            }
        }
    });
    let mut cache = HybridCache::default();
    let client = if packets {
        cache.dial_datagrams(&a, &[9; 32], true)
    } else {
        cache.dial_streams(&a, &[9; 32])
    }
    .unwrap();
    let (server, _socket) = worker.join().unwrap();
    (client, server)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streams::Event;

    use super::streams_pair as pair;
    #[test]
    fn congestion_threshold_tracks_the_link_on_every_path() {
        let (mut c, mut s) = pair();
        c.configure_link(948, false).unwrap();
        c.enable_cc();
        let spare = UdpSocket::bind("127.0.0.1:0").unwrap();
        spare.connect("127.0.0.1:4567").unwrap();
        c.add_path(&spare).unwrap();
        assert_eq!(c.paths().count(), 2);
        for n in [948, 2048, 1273, 1452] {
            c.configure_link(n, false).unwrap();
            assert!(
                c.paths()
                    .all(|p| p.mss == n && p.congestion_window == 32 * u64::from(n))
            );
        }
        let f = encode(&Packet {
            frame: Frame::Empty,
            report_requested: false,
            fields: vec![crate::Field {
                tag: 17,
                value: &[0, 1, 3, 132, 3, 182, 3, 180],
            }],
        })
        .unwrap();
        c.receive(&s.tx.seal(&f).unwrap()).unwrap();
        // 900..950 is excluded. The permanent peer ceiling is 948.
        assert_eq!(c.wire_limit(), 899);
        assert!(
            c.paths()
                .all(|p| p.mss == 948 && p.congestion_window == 32 * 948)
        );
    }
    #[test]
    fn first_round_trip_is_a_hint_until_delivery_is_measured() {
        let (mut c, mut s) = pair();
        let trip = c.handshake_rtt().unwrap();
        assert!(trip > Duration::ZERO);
        assert_eq!(c.paths().next().unwrap().srtt, trip);
        assert_eq!(c.paths().next().unwrap().rtt_variance, trip / 2);
        assert!(c.routes.entries[0].path.minimum.is_zero());
        let spare = UdpSocket::bind("127.0.0.1:0").unwrap();
        spare.connect("127.0.0.1:4567").unwrap();
        c.add_path(&spare).unwrap();
        assert!(c.paths().all(|p| p.srtt == trip));
        assert!(s.handshake_rtt().is_none());
        let frame = encode(&Packet {
            frame: Frame::Data {
                seq: 1,
                payload: b"one",
            },
            fields: vec![],
            report_requested: false,
        })
        .unwrap();
        let first = c.tx.seal(&frame).unwrap();
        s.receive(&first).unwrap();
        let responder = s.handshake_rtt().unwrap();
        assert!(!responder.is_zero());
        assert_eq!(s.paths().next().unwrap().srtt, responder);
        let second = c.tx.seal(&frame).unwrap();
        s.receive(&second).unwrap();
        assert_eq!(s.handshake_rtt(), Some(responder));
    }

    #[test]
    fn frequency_declaration_respects_profile_and_existing_fields() {
        let (mut client, _) = pair();
        client
            .configure_profile(
                Sizes {
                    low: 393,
                    high: 536,
                    largest: 1273,
                },
                true,
            )
            .unwrap();
        client.enable_cc();
        let now = Instant::now();
        // Appending ten bytes here would enter the forbidden interval.
        let mut blocked = vec![20; 390 - client.overhead()];
        client.ask_on_data(&mut blocked, now);
        assert_eq!(blocked.len() + client.overhead(), 390);
        let mut full = vec![20; 1273 - client.overhead()];
        client.ask_on_data(&mut full, now);
        assert_eq!(full.len() + client.overhead(), 1273);
        let value = [17, 0, 1];
        let mut old = encode(&Packet {
            frame: Frame::Data {
                seq: 12,
                payload: b"sample",
            },
            fields: vec![crate::Field {
                tag: 2,
                value: &value,
            }],
            report_requested: false,
        })
        .unwrap();
        client.ask_on_data(&mut old, now);
        let parsed = decode(&old).unwrap();
        assert_eq!(parsed.fields.len(), 2);
        assert_eq!(parsed.fields[0].value, value);
        assert_eq!(parsed.fields[1].tag, 0x17);
        assert_eq!(&parsed.fields[1].value[2..], &250000_u32.to_be_bytes());
        let mut next = vec![3];
        let before = client.reports.deadline();
        client.ask_on_data(&mut next, now + Duration::from_millis(1));
        assert_eq!(decode(&next).unwrap().fields[0].tag, 0x17);
        assert_eq!(before, client.reports.deadline());
    }

    #[test]
    fn an_outage_only_reassigns_packets_after_a_valid_replacement() {
        let (a, _) = pair();
        let old = a.id();
        let mut peer = StreamPeer::new("a", a, 9).unwrap();
        let id = peer.connection().open("app").unwrap();
        peer.connection().write(id, &[1; 4096]).unwrap();
        let now = Instant::now();
        while peer.connection().poll_transmit(now).is_some() {}
        let stats = peer.connection().coding_stats();
        assert!(stats.sources >= 3);
        let (other, _) = pair();
        assert!(
            peer.replace_after_outage(&"b", other, Instant::now())
                .is_err()
        );
        assert_eq!(peer.session().id(), old);
        assert_eq!(peer.connection().coding_stats().departed_paths, 0);
        let (next, _) = pair();
        peer.replace_after_outage(&"a", next, Instant::now())
            .unwrap();
        let after = peer.connection().coding_stats();
        assert_eq!(after.departed_paths, 1);
        assert_eq!(after.rerouted_repairs, stats.sources * 2);
        assert!(peer.accepts(old, now + Duration::from_millis(50)));
        assert!(!peer.accepts(old, now + Duration::from_secs(5)));
    }

    #[test]
    fn do_not_abandon_current_streams_on_incompatible_replacement() {
        let (a, b) = pair();
        let old = a.id();
        let mut c = StreamPeer::new("one", a, 7).unwrap();
        let mut s = StreamPeer::new("one", b, 7).unwrap();
        let (next, other) = pair();
        assert!(c.replace(&"two", next, Instant::now()).is_err());
        assert!(s.replace(&"one", other, Instant::now()).is_err());
        let id = c.connection().open("wide").unwrap();
        c.connection().write(id, &[1; 2000]).unwrap();
        let t = Instant::now();
        while c.connection().poll_transmit(t).is_some() {}
        let (mut too_small, _) = pair();
        too_small.configure_link(508, false).unwrap();
        assert!(c.replace(&"one", too_small, Instant::now()).is_err());
        assert_eq!(old, c.session().id());
        assert_eq!(old, s.session().id());
        c.connection().open("target").unwrap();
        let (mut narrower, _) = pair();
        narrower.configure_link(948, false).unwrap();
        let room = narrower.stream_payload_limit();
        c.replace(&"one", narrower, Instant::now()).unwrap();
        assert_eq!(c.connection().packet_limit(), room);
    }

    #[test]
    fn temporary_sweep_does_not_prevent_replacing_a_lost_path() {
        let (a, _) = pair();
        let mut c = StreamPeer::new(1, a, 7).unwrap();
        let id = c.connection().open("wide").unwrap();
        c.connection().write(id, &[1; 3000]).unwrap();
        let t = Instant::now();
        while c.connection().poll_transmit(t).is_some() {}
        // No report has yet confirmed this provisional ceiling.
        c.live.routes.entries[0].reach.too_big(850);
        let (next, _) = pair();
        let before = next.stream_payload_limit();
        c.replace(&1, next, Instant::now()).unwrap();
        let current = c.live.stream_payload_limit();
        assert!(current < 508 && current < before);
        assert!(c.connection.check_move(current, current).is_err());
        assert_eq!(c.connection.packet_limit(), current);
        assert_eq!(c.live.repair_limit(), before);
    }

    #[test]
    fn idle_peer_can_follow_a_smaller_usable_profile() {
        let (a, _) = pair();
        let mut c = StreamPeer::new((), a, 7).unwrap();
        let (mut next, _) = pair();
        next.configure_profile(
            Sizes {
                low: 393,
                high: 536,
                largest: 508,
            },
            false,
        )
        .unwrap();
        let room = next.stream_payload_limit();
        assert!(room < 384);
        c.replace(&(), next, Instant::now()).unwrap();
        let conn = c.connection();
        assert_eq!(conn.packet_limit(), room);
        conn.open(&"x".repeat(255)).unwrap();
        let now = Instant::now();
        while let Some(p) = conn.poll_transmit(now) {
            assert!(p.len() <= room);
        }
    }

    #[test]
    fn lost_notice_then_late_packet_is_delivered_without_reverting() {
        let (a, b) = pair();
        let old = a.id();
        let mut c = StreamPeer::new(1, a, 7).unwrap();
        let mut s = StreamPeer::new(1, b, 7).unwrap();
        let outgoing = UdpSocket::bind("127.0.0.1:0").unwrap();
        let incoming = UdpSocket::bind("127.0.0.1:0").unwrap();
        incoming
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let addr = incoming.local_addr().unwrap();
        let id = c.connection().open("stream").unwrap();
        c.connection().write(id, b"in flight").unwrap();
        c.flush(&outgoing, addr).unwrap();
        let mut late = [0; 1500];
        let n = incoming.recv(&mut late).unwrap();
        let (next, mut candidate) = pair();
        let new = next.id();
        let t = Instant::now();
        c.replace(&1, next, t).unwrap();
        c.announce_move(&outgoing, addr, t).unwrap();
        let mut buf = [0; 1500];
        incoming.recv(&mut buf).unwrap(); // discard first notice
        // The next ordinary packet carries the outstanding declaration,
        // even before the standalone timer comes due.
        c.live.transmit(&outgoing, addr, vec![3]).unwrap();
        let len = incoming.recv(&mut buf).unwrap();
        candidate.receive(&buf[..len]).unwrap();
        assert_eq!(candidate.replaces(), Some(old));
        s.replace(&1, candidate, t).unwrap();
        s.receive(
            &late[..n],
            outgoing.local_addr().unwrap(),
            t + Duration::from_secs(1),
        )
        .unwrap();
        assert!(matches!(
            s.connection().poll_event(),
            Some(Event::Opened { .. })
        ));
        assert_eq!(
            s.connection().poll_event(),
            Some(Event::Data {
                id,
                bytes: b"in flight".to_vec()
            })
        );
        assert_eq!(s.session().id(), new);
        assert!(s.accepts(old, t + GRACE - Duration::from_millis(1)));
        assert!(!s.accepts(old, t + GRACE));
    }

    #[test]
    fn a_confirmed_move_still_gets_fresh_proofs_on_the_grace_clock() {
        let (a, mut old) = pair();
        let (next, mut candidate) = pair();
        let mut c = StreamPeer::new("one", a, 5).unwrap();
        let outgoing = UdpSocket::bind("127.0.0.1:0").unwrap();
        let incoming = UdpSocket::bind("127.0.0.1:0").unwrap();
        incoming
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let addr = incoming.local_addr().unwrap();
        let t = Instant::now();
        c.replace(&"one", next, t).unwrap();
        let ms = Duration::from_millis;
        let mut buf = [0; 1452];
        for (i, offset) in [0, 150, 600].into_iter().enumerate() {
            assert_eq!(c.live.migration.deadline(), Some(t + ms(offset)));
            let version = i as u8 + 1;
            c.announce_move(&outgoing, addr, t + ms(offset)).unwrap();
            let len = incoming.recv(&mut buf).unwrap();
            candidate.receive(&buf[..len]).unwrap();
            assert_eq!(
                candidate.migration.received.as_ref().unwrap().0,
                u16::from(version)
            );
            // Opening a proof on each reminder checks it was freshly
            // sealed and still refers to the same predecessor.
            candidate.verify_move(&mut old).unwrap();
            c.live.confirm(&[PLACE, 0, version - 1], t + ms(offset + 1));
            assert!(c.live.migration.declaration.deadline().is_some());
            if i < 2 {
                c.live.confirm(&[PLACE, 0, version], t + ms(offset + 2));
                assert_eq!(c.live.migration.declaration.deadline(), None);
            }
        }
        c.retire(t + GRACE);
        assert_eq!(c.live.migration.deadline(), None);
        assert!(!c.accepts(old.id(), t + GRACE));
    }

    #[test]
    fn a_full_stream_flight_can_identify_the_replaced_session() {
        let (a, mut old) = pair();
        let mut c = StreamPeer::new(1, a, 7).unwrap();
        let id = c.connection().open("stream").unwrap();
        c.connection().write(id, &[7; 32768]).unwrap();
        let (next, mut candidate) = pair();
        let outgoing = UdpSocket::bind("127.0.0.1:0").unwrap();
        let incoming = UdpSocket::bind("127.0.0.1:0").unwrap();
        incoming
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let addr = incoming.local_addr().unwrap();
        let now = Instant::now();
        c.replace(&1, next, now).unwrap();
        assert!(c.live.move_room() >= 36);
        c.flush(&outgoing, addr).unwrap();
        let mut buf = [0; 2048];
        loop {
            let n = incoming.recv(&mut buf).unwrap();
            if n < 800 {
                continue;
            }
            assert!(n <= c.live.wire_limit());
            candidate.receive(&buf[..n]).unwrap();
            break;
        }
        assert_eq!(candidate.replaces(), Some(old.id()));
        candidate.verify_move(&mut old).unwrap();
        assert_eq!(candidate.take_stream_packet().unwrap().0, 7);
        c.live.confirm(&[PLACE, 0, 1], Instant::now());
        assert_eq!(c.live.move_room(), 0);
    }
}
