//! The tunnel only multiplexes tokens. Reliability belongs to the connection,
//! which the caller can keep across replacement sessions.
use super::*;
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Packets {
    sent: VecDeque<u32>,
    heard: VecDeque<u32>,
    queue: VecDeque<(u32, u8, Vec<u8>)>,
}
fn remember(list: &mut VecDeque<u32>, token: u32) {
    list.retain(|&n| n != token);
    list.push_front(token);
    list.truncate(8);
}
impl Packets {
    pub(super) fn receive(&mut self, id: usize, kind: u8, body: &[u8]) -> R<()> {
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
        self.queue.push_back((token, id as u8, data.to_vec()));
        Ok(())
    }
}
impl Session {
    fn policy(&self, id: usize, overhead: usize) -> crate::streams::policy::Policy {
        let mss = self.outbound_max() as usize;
        let path = &self.routes.entries[id].path;
        crate::streams::policy::Policy {
            loss: path.stream_loss,
            spell_loss: path.rates.spells(),
            bdp: path.pacer.as_ref().map_or(0, |p| p.bdp()),
            mss,
            limited: false,
            background: path.pacer.as_ref().and_then(|p| p.random_loss()),
            passed: path.lengths.passed.saturating_sub(overhead),
            drops: path.lengths.drops.saturating_sub(overhead),
            compact: self.tx.short,
            burst_loss: None,
        }
    }
    /// Refresh delivery estimates on the steady path. Use flush_stream for
    /// path-aware scheduling when multiple sockets are available.
    pub fn update_stream(&mut self, conn: &mut crate::streams::Connection) -> R<()> {
        let overhead = self.stream_overhead(conn.token());
        conn.follow_limit(self.wire_limit().saturating_sub(overhead))?;
        let id = self.routes.steady();
        let mut policy = self.policy(id, overhead);
        let path = &mut self.routes.entries[id].path;
        if let Some(p) = &mut path.pacer
            && let Some(gap) = conn.take_pacing_gap(0)
        {
            p.gap(gap);
        }
        if let Some(p) = &path.pacer {
            let now = Instant::now();
            let mut v = p.stream_view(0, path, policy, overhead);
            let long = conn.steady_demand(&v);
            policy.limited = path
                .pacer
                .as_mut()
                .unwrap()
                .offer(if long { 1 << 30 } else { conn.backlog() }, now);
            let p = path.pacer.as_ref().unwrap();
            v.policy = policy;
            v.budget = p.stream_budget(path.srtt, path.variance, overhead);
            conn.set_send_budget(v.budget)?;
            conn.delivery(&v, now, long);
        } else {
            conn.set_rtt(path.srtt);
        }
        conn.set_policy(policy);
        Ok(())
    }
    /// Drain a bounded number of stream packets. The caller still handles
    /// received data, session timers and authenticated tunnel replies.
    pub fn flush_stream(
        &mut self,
        sock: &UdpSocket,
        peer: SocketAddr,
        conn: &mut crate::streams::Connection,
    ) -> R<usize> {
        let mut count = 0;
        if self.routes.entries[0].path.pacer.is_none() {
            self.update_stream(conn)?;
            while count < 64 {
                let Some(data) = conn.poll_transmit(Instant::now()) else {
                    break;
                };
                self.send_stream_packet(sock, peer, conn.token(), &data)?;
                count += 1;
            }
            return Ok(count);
        }
        let overhead = self.stream_overhead(conn.token());
        let now = Instant::now();
        let waiting = conn.backlog();
        let (ids, limit) = self.routes.stream_paths(now, waiting > 0);
        self.refresh_mss();
        conn.follow_limit(self.wire_limit().saturating_sub(overhead))?;
        let mut views = Vec::with_capacity(ids.len());
        for id in ids {
            let policy = self.policy(id, overhead);
            let path = &self.routes.entries[id].path;
            let pacer = path.pacer.as_ref().ok_or("unconfigured path")?;
            let (confirmed, bytes) = pacer.flight();
            conn.tunnel_flight(id, confirmed, bytes, path.unconfirmed_since(confirmed));
            views.push(pacer.stream_view(id, path, policy, overhead));
        }
        let offers = conn.prepare_paths(&views, limit, now);
        for v in &mut views {
            let path = &mut self.routes.entries[v.id].path;
            if let Some(p) = &mut path.pacer {
                p.path_action(conn.path_action(v.id), now);
                v.policy.limited = offers[v.id].is_none_or(|n| p.offer(n, now));
                v.budget = p.stream_budget(path.srtt, path.variance, v.budget.overhead);
                conn.path_delivery(v, now);
            }
        }
        while count < 64 {
            let Some(tx) = conn.poll_on(&views, Instant::now(), 64 - count)? else {
                break;
            };
            self.send_stream_on(tx.id, sock, peer, conn.token(), &tx.data, false)?;
            if let Some(gap) = conn.take_pacing_gap(tx.id)
                && let Some(p) = &mut self.routes.entries[tx.id].path.pacer
            {
                p.gap(gap);
            }
            count += 1;
            for (id, data) in tx.copies {
                self.send_stream_on(id, sock, peer, conn.token(), &data, true)?;
                count += 1;
            }
        }
        // The sender emptied its queue while the link still had room.
        // An idle helper can also be application-limited during a transfer.
        let empty = conn.backlog() == 0;
        for v in views {
            if (empty || offers[v.id] == Some(0))
                && conn.has_capacity(v.id, v.budget)
                && let Some(p) = &mut self.routes.entries[v.id].path.pacer
            {
                p.dry();
            }
        }
        Ok(count)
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
        self.streams.queue.front().map(|(token, ..)| *token)
    }
    pub fn take_stream_packet(&mut self) -> Option<(u32, Vec<u8>)> {
        self.take_stream_packet_on()
            .map(|(token, _, data)| (token, data))
    }
    /// Return token, authenticated path ID and stream packet.
    pub fn take_stream_packet_on(&mut self) -> Option<(u32, u8, Vec<u8>)> {
        self.streams.queue.pop_front()
    }
    fn short_stream(&self, token: u32) -> bool {
        self.tx.short
            && self.streams.heard.iter().find(|&&n| n as u8 == token as u8) == Some(&token)
    }
    fn stream_overhead(&self, token: u32) -> usize {
        self.overhead() + if self.short_stream(token) { 2 } else { 7 }
    }
    /// Payload limit for the currently selected header of a known token.
    pub fn stream_payload_limit_for(&self, token: u32) -> usize {
        self.wire_limit()
            .saturating_sub(self.stream_overhead(token))
    }
    /// Payload limit with the full token and an explicit length.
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
        let id = self.routes.steady();
        self.send_stream_on(id, sock, peer, token, data, false)
    }
    fn send_stream_on(
        &mut self,
        id: usize,
        sock: &UdpSocket,
        peer: SocketAddr,
        token: u32,
        data: &[u8],
        copy: bool,
    ) -> R<()> {
        let mut shape = self.shape();
        let short = self.short_stream(token);
        // A packet may already be coded into a stripe before the latest
        // path estimate arrived. It can never exceed the configured cap.
        let mut header = shape.header(data.len(), short.then_some(2));
        if header.is_none() {
            shape = self
                .link
                .shape(usize::from(self.link.limit()), self.overhead());
            header = shape.header(data.len(), short.then_some(2));
        }
        if !self.streams_available() || data.is_empty() || header.is_none() {
            return Err(format!("stream packet with {} payload bytes cannot fit a {} byte envelope (short header {short}, overhead {}, Streams {})", data.len(), shape.limit,self.overhead(),self.streams_available()).into());
        }
        let mut frame = if header == Some(2) {
            vec![19, token as u8]
        } else {
            let mut h = vec![15];
            h.extend((data.len() as u16).to_be_bytes());
            h.extend(token.to_be_bytes());
            h
        };
        frame.extend(data);
        frame.resize(shape.padded(frame.len()), 0);
        // The upstream stream sender paces from tunnel reports. Include
        // the delivery sample in the same datagram as the stream TALLY.
        if !copy
            && data[0] == 0
            && let Some((reported, _)) = self
                .routes
                .entries
                .iter()
                .enumerate()
                .map(|(i, r)| (i, r.stats.bytes - r.stats.told.map_or(0, |t| t.1)))
                .filter(|(_, n)| *n > 0)
                .max_by_key(|&(_, n)| n)
        {
            let (tag, value) = self.report_value(reported);
            let full = frame.len() + value.len() + 4;
            if shape.fits(full) && shape.padded(full) == full {
                frame[0] |= 128;
                frame.extend([tag, value.len() as u8]);
                frame.extend(&value);
                frame.extend(((value.len() + 2) as u16).to_be_bytes());
            } else {
                self.routes.entries[reported].stats.requested = true;
                self.answer(sock, peer)?;
            }
        }
        self.write_on(
            id,
            sock,
            peer,
            frame,
            !copy && crate::streams::carries(data),
        )?;
        remember(&mut self.streams.sent, token);
        Ok(())
    }
}

#[test]
fn require_known_token() {
    let mut packets = Packets::default();
    assert!(packets.receive(3, 19, &[1, 5]).is_err());
    remember(&mut packets.sent, 0x101);
    packets.receive(3, 19, &[1, 5]).unwrap();
    assert_eq!(packets.queue.pop_front(), Some((0x101, 3, vec![5])));
    assert!(packets.receive(3, 15, &[0, 2, 0, 0, 0, 0, 1]).is_err());
}
