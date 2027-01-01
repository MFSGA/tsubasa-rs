//! A single Streams scheduling turn. Never wait for a batch to fill.
//! The session still selects and authenticates each datagram separately.
use super::*;

pub(in crate::session) struct Burst<'a> {
    pub(in crate::session) sock: &'a UdpSocket,
    pub(in crate::session) peer: SocketAddr,
    batch: bool,
    queue: Vec<Sealed>,
    // Queue entries completed by the local protocol, including the prefix
    // of a short write. This follows send_one's MTU handling, not the
    // physical byte counter in record_write.
    completed: usize,
}
impl<'a> Burst<'a> {
    pub(in crate::session) fn new(sock: &'a UdpSocket, peer: SocketAddr) -> Self {
        Self {
            sock,
            peer,
            batch: true,
            queue: Vec::new(),
            completed: 0,
        }
    }

    pub(in crate::session) fn single(sock: &'a UdpSocket, peer: SocketAddr) -> Self {
        Self {
            batch: false,
            ..Self::new(sock, peer)
        }
    }

    pub(in crate::session) fn write(
        &mut self,
        session: &mut Session,
        id: usize,
        frame: Vec<u8>,
        carries: bool,
    ) -> R<()> {
        if self.queue.len() == STREAM_BURST {
            self.flush(session)?;
        }
        let pkt = session.seal_for_send(id, frame, carries)?;
        self.push(session, id, pkt)
    }

    // STREAM selects reports before padding. DATA takes them here after
    // declarations, as in seal_for_send. Flush before numbering this
    // packet because a GSO delivery probe can also consume a number.
    pub(in crate::session) fn write_prepared(
        &mut self,
        session: &mut Session,
        id: usize,
        mut packet: Vec<u8>,
        carries: bool,
    ) -> R<()> {
        if self.queue.len() == STREAM_BURST {
            self.flush(session)?;
        }
        if session.chain.is_some() {
            return Err("upgrade pending".into());
        }
        let offset = session.tx.header_len();
        let kind = packet[offset] & 63;
        debug_assert!(matches!(kind, 1 | 15 | 19 | 20));
        session.ask_at(&mut packet, offset, Instant::now());
        if matches!(kind, 1 | 20) {
            session.ride_reports_at(id, &mut packet, offset);
        }
        let frame = session.mark_for_send(id, &mut packet[offset..]);
        let (wire, ctr) = session.tx.seal_prepared(id, packet).map_err(|_| "seal")?;
        self.push(
            session,
            id,
            Sealed {
                wire,
                ctr,
                frame,
                carries,
            },
        )
    }

    fn push(&mut self, session: &mut Session, id: usize, pkt: Sealed) -> R<()> {
        // Alternate sockets and per-path copies must keep their exact route.
        // A lone feedback packet can leave as soon as it is ready.
        if self.batch
            && cfg!(target_os = "linux")
            && (pkt.carries || !self.queue.is_empty())
            && session.routes.entries.len() == 1
            && session.routes.entries[0].socket.is_none()
        {
            self.queue.push(pkt);
            Ok(())
        } else {
            session.send_one(id, self.sock, self.peer, pkt)
        }
    }

    #[cfg(feature = "transport")]
    pub(in crate::session) fn tail(&self) -> usize {
        self.completed + self.queue.len()
    }

    #[cfg(feature = "transport")]
    pub(in crate::session) fn report(&self, ends: &[usize], status: &mut [bool]) {
        for (flag, &end) in status.iter_mut().zip(ends) {
            *flag = end <= self.completed;
        }
    }

    pub(in crate::session) fn flush(&mut self, session: &mut Session) -> R<()> {
        #[cfg(target_os = "linux")]
        let mut trial = None;
        #[cfg(target_os = "linux")]
        if self.queue.len() > 1 {
            let addr = session.routes.entries[0].peer.unwrap_or(self.peer);
            // Measure a common departure time, before the kernel handles
            // the burst. Count only packets accepted by the socket.
            let sent_at = Instant::now();
            let (done, range) = segments::transmit(session, self.sock, addr, &self.queue, sent_at);
            trial = range;
            self.completed += done;
            for pkt in self.queue.drain(..done) {
                session.record_write(0, pkt, sent_at);
            }
        }
        // A partial send consumes a prefix. Retry only the unsent suffix
        // using the original per-datagram MTU and socket error handling.
        for pkt in self.queue.drain(..) {
            session.send_one(0, self.sock, self.peer, pkt)?;
            self.completed += 1;
        }
        #[cfg(target_os = "linux")]
        if let Some(range) = trial {
            segments::ask(session, self.sock, self.peer, range)?;
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(super) fn send_many(sock: &UdpSocket, peer: SocketAddr, packets: &[Sealed]) -> usize {
    use rustix::net::{MMsgHdr, SendAncillaryBuffer, SendFlags, addr::SocketAddrArg, sendmmsg};
    use std::io::IoSlice;
    if let [pkt] = packets {
        return usize::from(send_wire(sock, peer, &pkt.wire).is_ok());
    }
    let addr = peer.as_any();
    let iov: Vec<_> = packets.iter().map(|p| [IoSlice::new(&p.wire)]).collect();
    let mut ancillary: [SendAncillaryBuffer; STREAM_BURST] =
        std::array::from_fn(|_| SendAncillaryBuffer::default());
    let mut headers: Vec<_> = iov
        .iter()
        .zip(&mut ancillary)
        .map(|(buf, control)| MMsgHdr::new_with_addr(&addr, buf, control))
        .collect();
    // If batching is unavailable, the ordinary send path still works.
    sendmmsg(sock, &mut headers, SendFlags::empty()).unwrap_or(0)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[cfg(feature = "transport")]
    #[test]
    fn failed_flush_preserves_only_the_completed_prefix() {
        let (mut session, _) = migration::streams_pair();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut burst = Burst::new(&tx, rx.local_addr().unwrap());
        let data = vec![15, 0, 1, 0, 0, 0, 1, 1];
        session.routes.entries[0].peer = None;
        burst.write(&mut session, 0, data.clone(), true).unwrap();
        let first = burst.tail();
        assert_eq!(first, 1);
        // One complete message and the first fragment of the next have
        // already left when the second fragment hits the failing socket.
        burst.write(&mut session, 0, data.clone(), true).unwrap();
        burst.flush(&mut session).unwrap();
        assert_eq!(burst.completed, 2);

        // Sending to port zero produces a terminal error on Linux. Draining
        // the queue on error must not mark those frames as accepted.
        session.routes.entries[0].peer = Some("127.0.0.1:0".parse().unwrap());
        burst.write(&mut session, 0, data.clone(), true).unwrap();
        let second = burst.tail();
        burst.write(&mut session, 0, data, true).unwrap();
        let last = burst.tail();
        assert!(burst.flush(&mut session).is_err());
        assert!(burst.queue.is_empty());
        let mut flags = [true; 4];
        burst.report(&[first, second, last, usize::MAX], &mut flags);
        assert_eq!(flags, [true, false, false, false]);
    }

    #[test]
    fn partial_batch_retries_only_the_suffix_and_counts_emitted_bytes() {
        let (mut session, _) = migration::streams_pair();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let addr = rx.local_addr().unwrap();
        session.routes.entries[0].peer = Some(addr);
        let mut burst = Burst::new(&tx, tx.local_addr().unwrap());
        for i in 1..=3 {
            let data = [15, 0, 1, 0, 0, 0, 1, i];
            if i == 2 {
                burst.write(&mut session, 0, data.to_vec(), true).unwrap();
            } else {
                let mut packet = session.start_packet(data.len()).unwrap();
                packet.extend_from_slice(&data);
                let allocation = packet.as_ptr();
                burst.write_prepared(&mut session, 0, packet, true).unwrap();
                assert_eq!(burst.queue.last().unwrap().wire.as_ptr(), allocation);
            }
        }
        assert_eq!(burst.queue.len(), 3);
        let first = burst.queue[0].wire.clone();
        let last = burst.queue[2].wire.clone();
        // Force EMSGSIZE on the second packet. Linux accepts the first
        // entry and returns a short count even though the third fits.
        burst.queue[1].wire.resize(65535, 0);
        let before = (session.outgoing.wire, session.routes.traffic);
        burst.flush(&mut session).unwrap();
        assert!(burst.queue.is_empty());
        let emitted = (first.len() + last.len()) as u64;
        assert_eq!(session.outgoing.wire - before.0, emitted);
        assert_eq!(session.routes.traffic - before.1, emitted);
        #[cfg(feature = "transport")]
        {
            // EMSGSIZE is a nonterminal path MTU signal in send_one. The
            // application accepted all three, but only two reached the wire.
            let mut flags = [false; 3];
            burst.report(&[1, 2, 3], &mut flags);
            assert_eq!(flags, [true; 3]);
        }
        // Ordinary datagram accounting excludes Streams.
        assert_eq!(session.datagram_stats().wire_bytes, 0);
        let mut buf = [0; 2048];
        for wire in [first, last] {
            let n = rx.recv(&mut buf).unwrap();
            assert_eq!(&buf[..n], wire);
        }
        rx.set_nonblocking(true).unwrap();
        assert_eq!(
            rx.recv(&mut buf).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn connected_batch_preserves_packet_boundaries_and_order() {
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let addr = rx.local_addr().unwrap();
        tx.connect(addr).unwrap();
        let packets: Vec<_> = (0..STREAM_BURST)
            .map(|i| Sealed {
                wire: vec![i as u8; 32 + i],
                ctr: i as u64,
                frame: calibration::SentFrame::new(&[15]),
                carries: true,
            })
            .collect();
        assert_eq!(send_many(&tx, addr, &packets), packets.len());
        let mut buf = [0; 128];
        for packet in packets {
            let n = rx.recv(&mut buf).unwrap();
            assert_eq!(&buf[..n], packet.wire);
        }
    }
}
