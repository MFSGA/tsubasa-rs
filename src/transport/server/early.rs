//! Packet-mode data can outrun the first Streams packet with the token.
//! Keep arrival order until the connection can validate the queued packets.
use super::PENDING_BYTES;
use crate::streams::{Connection, MAX_STREAMS};

#[derive(Default)]
pub(super) struct Datagrams {
    packets: Vec<Box<[u8]>>,
    bytes: usize,
}

impl Datagrams {
    pub(super) fn push(&mut self, data: Vec<u8>) {
        // Keep the original allowance for 32 large messages. Beyond that,
        // fit a first small packet for every possible stream within the
        // same byte budget as the pending session's Streams queue.
        let count = self.packets.len();
        if count == MAX_STREAMS || (count >= 32 && self.bytes + data.len() > PENDING_BYTES) {
            return;
        }
        self.bytes += data.len();
        self.packets.push(data.into_boxed_slice());
    }

    pub(super) fn dispatch(self, conn: &mut Connection) {
        for packet in self.packets {
            let _ = conn.receive_datagram_packet(&packet);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streams::{DatagramPacket, Event};

    #[test]
    fn only_matching_datagrams_arrive_after_the_open() {
        let mut client = Connection::new(7, true);
        let mut server = Connection::new(7, false);
        let id = client.open_udp("example.test:53").unwrap();
        let mut queue = Datagrams::default();
        for (token, data) in [(7, &b"first"[..]), (8, b"wrong"), (7, b"")] {
            queue.push(DatagramPacket::new(token, id, data).unwrap().to_vec());
        }
        queue.dispatch(&mut server);
        assert!(server.poll_event().is_none());
        let at = std::time::Instant::now();
        while let Some(packet) = client.poll_transmit(at) {
            server.receive_at(&packet, at).unwrap();
        }
        assert!(matches!(server.poll_event(), Some(Event::Opened { id: n, .. }) if n == id));
        for bytes in [b"first".to_vec(), Vec::new()] {
            assert_eq!(server.poll_event(), Some(Event::Datagram { id, bytes }));
        }
        assert!(server.poll_event().is_none());
    }

    #[test]
    fn small_first_packets_fit_up_to_the_stream_limit() {
        let mut queue = Datagrams::default();
        let mut client = Connection::new(7, true);
        let mut server = Connection::new(7, false);
        for i in 0..MAX_STREAMS {
            let id = client.open_udp("example.test:53").unwrap();
            queue.push(
                DatagramPacket::new(7, id, &[i as u8; 128])
                    .unwrap()
                    .to_vec(),
            );
        }
        let extra = DatagramPacket::new(7, 1 + 2 * MAX_STREAMS as u64, b"extra")
            .unwrap()
            .to_vec();
        queue.push(extra.clone());
        assert_eq!(queue.packets.len(), MAX_STREAMS);
        queue.dispatch(&mut server);
        // Data alone cannot hand off a flow. Each distinct early ID uses
        // one of this connection's slots until OPEN or session teardown.
        assert!(server.poll_event().is_none());
        assert!(server.receive_datagram_packet(&extra).is_err());
        // The OPENs span multiple congestion windows. Return the peer's
        // reports and advance both clocks as the listener would.
        let start = std::time::Instant::now();
        for tick in 0..32 {
            let at = start + std::time::Duration::from_millis(tick * 5);
            while let Some(packet) = client.poll_transmit(at) {
                server.receive_at(&packet, at).unwrap();
            }
            while let Some(packet) = server.poll_transmit(at) {
                client.receive_at(&packet, at).unwrap();
            }
        }
        let mut opened = std::collections::BTreeSet::new();
        for _ in 0..MAX_STREAMS {
            let Some(Event::Opened { id, .. }) = server.poll_event() else {
                panic!("expected another OPEN after {} streams", opened.len())
            };
            assert!(opened.insert(id));
            let bytes = vec![(id / 2) as u8; 128];
            assert_eq!(server.poll_event(), Some(Event::Datagram { id, bytes }));
        }
        assert!(server.poll_event().is_none());
    }

    #[test]
    fn extra_packets_must_fit_the_byte_budget() {
        let mut queue = Datagrams::default();
        for _ in 0..32 {
            queue.push(vec![0; PENDING_BYTES / 32 - 1]);
        }
        queue.push(vec![1; 33]);
        queue.push(vec![2; 32]);
        queue.push(vec![3]);
        assert_eq!(queue.bytes, PENDING_BYTES);
        assert_eq!(queue.packets.len(), 33);
        assert_eq!(queue.packets.last().unwrap().as_ref(), [2; 32]);

        let mut large = Datagrams::default();
        for _ in 0..33 {
            large.push(vec![1; 16 << 10]);
        }
        assert_eq!(large.packets.len(), 32);
    }
}
