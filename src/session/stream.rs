//! The tunnel only multiplexes tokens. Reliability belongs to the connection,
//! which the caller can keep across replacement sessions.
use super::*;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Packets {
    sent: VecDeque<u32>,
    heard: VecDeque<u32>,
    queue: VecDeque<(u32, Vec<u8>)>,
}
fn remember(list: &mut VecDeque<u32>, token: u32) {
    list.retain(|&n| n != token);
    list.push_front(token);
    list.truncate(8);
}
impl Packets {
    pub(super) fn receive(&mut self, kind: u8, body: &[u8]) -> R<()> {
        let (token, data) = if kind == 19 {
            let (&low, data) = body.split_first().ok_or("missing short token")?;
            let &token = self
                .sent
                .iter()
                .find(|&&n| n as u8 == low)
                .ok_or("unknown stream token")?;
            (token, data)
        } else {
            let (h, p) = body.split_at_checked(6).ok_or("truncated stream header")?;
            let n = u16::from_be_bytes(h[..2].try_into()?) as usize;
            (
                u32::from_be_bytes(h[2..].try_into()?),
                p.get(..n).ok_or("stream length")?,
            )
        };
        if data.is_empty() || data.len() > 2048 || self.queue.len() >= 256 {
            return Err("stream packet bounds".into());
        }
        remember(&mut self.heard, token);
        self.queue.push_back((token, data.to_vec()));
        Ok(())
    }
}
impl Session {
    /// Refresh stream sizing from the authenticated delivery reports.
    /// Call before draining the connection. The application still owns I/O.
    pub fn update_stream(&mut self, conn: &mut crate::streams::Connection) -> R<()> {
        let overhead = self.overhead() + 7;
        let mss = self.wire_limit();
        let path = &mut self.routes.entries[0].path;
        let mut limited = false;
        if let Some(p) = &mut path.pacer {
            limited = p.offer(conn.backlog(), Instant::now());
            conn.set_send_budget(p.stream_budget(path.srtt, path.variance, overhead))?;
        } else {
            conn.set_rtt(path.srtt);
        }
        conn.set_policy(crate::streams::policy::Policy {
            loss: path.stream_loss,
            bdp: path.pacer.as_ref().map_or(0, |p| p.bdp()),
            mss,
            limited,
            background: path.pacer.as_ref().and_then(|p| p.random_loss()),
            passed: path.passed.saturating_sub(overhead),
            compact: self.tx.short,
            ..Default::default()
        });
        Ok(())
    }

    pub fn separate_datagrams(&self) -> bool {
        self.caps & (STREAM | DATAGRAM | PACKET) == STREAM | DATAGRAM | PACKET
    }
    /// Send §5.13 application data. The caller assigns the ordinary session sequence number.
    pub fn send_stream_datagram(
        &mut self,
        sock: &UdpSocket,
        peer: SocketAddr,
        seq: u32,
        token: u32,
        id: u64,
        data: &[u8],
    ) -> R<()> {
        if !self.separate_datagrams() {
            return Err("separate stream datagrams not negotiated".into());
        }
        if data.len() > 1200
            && data[0] & 64 != 0
            && data.len() + 28 + self.overhead() + 4 > self.wire_limit()
        {
            return Err("QUIC packet would fragment".into());
        }
        let packet = crate::streams::datagram_packet(token, id, data)?;
        self.send_to(sock, peer, seq, &packet)
    }
    pub fn streams_available(&self) -> bool {
        self.caps & STREAM != 0
    }
    pub fn pending_stream_token(&self) -> Option<u32> {
        self.streams.queue.front().map(|(token, _)| *token)
    }
    pub fn take_stream_packet(&mut self) -> Option<(u32, Vec<u8>)> {
        self.streams.queue.pop_front()
    }
    pub fn stream_payload_limit(&self) -> usize {
        self.wire_limit().saturating_sub(self.overhead() + 7)
    }
    pub fn send_stream_packet(
        &mut self,
        sock: &UdpSocket,
        peer: SocketAddr,
        token: u32,
        data: &[u8],
    ) -> R<()> {
        if !self.streams_available() || data.is_empty() || data.len() > self.stream_payload_limit()
        {
            return Err("stream not negotiated or exceeds wire limit".into());
        }
        let mut frame = if self.tx.short
            && self.streams.heard.iter().find(|&&n| n as u8 == token as u8) == Some(&token)
        {
            vec![19, token as u8]
        } else {
            let mut h = vec![15];
            h.extend((data.len() as u16).to_be_bytes());
            h.extend(token.to_be_bytes());
            h
        };
        frame.extend(data);
        // The upstream stream sender paces from tunnel reports. Include
        // the delivery sample in the same datagram as the stream TALLY.
        let id = self.routes.pick(Instant::now());
        if data[0] == 0 && self.routes.entries[id].stats.packets > 0 {
            let (tag, value) = self.report_value(id);
            if frame.len() + value.len() + 4 + self.overhead() <= self.wire_limit() {
                frame[0] |= 128;
                frame.extend([tag, value.len() as u8]);
                frame.extend(&value);
                frame.extend(((value.len() + 2) as u16).to_be_bytes());
            } else {
                self.routes.entries[id].stats.requested = true;
                self.answer(sock, peer)?;
            }
        }
        self.send_on(id, sock, peer, frame)?;
        remember(&mut self.streams.sent, token);
        Ok(())
    }
}

#[test]
fn require_known_token() {
    let mut packets = Packets::default();
    assert!(packets.receive(19, &[1, 5]).is_err());
    remember(&mut packets.sent, 0x101);
    packets.receive(19, &[1, 5]).unwrap();
    assert_eq!(packets.queue.pop_front(), Some((0x101, vec![5])));
    assert!(packets.receive(15, &[0, 2, 0, 0, 0, 0, 1]).is_err());
}
