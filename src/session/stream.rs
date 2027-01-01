//! The tunnel only multiplexes tokens. Reliability belongs to the connection,
//! which the caller can keep across replacement sessions.
use super::*;
use std::collections::VecDeque;

use super::feedback::report_size;

fn reserved(count: usize, short: bool, bitmap: bool) -> usize {
    if count == 0 {
        0
    } else {
        count * report_size(short, bitmap) + 2
    }
}

/// Packets buffered between Session::receive_from and delivery to Streams.
/// Peaks and drops are cumulative for this session, including handovers.
#[derive(Clone, Copy, Debug, Default)]
pub struct StreamQueueStats {
    pub packets: usize,
    pub bytes: usize,
    pub peak_packets: usize,
    pub peak_bytes: usize,
    pub dropped: u64,
}

#[derive(Default)]
pub(super) struct Packets {
    retold: u16,
    stats: StreamQueueStats,
    limit: Option<usize>,
    sent: VecDeque<u32>,
    heard: VecDeque<u32>,
    queue: VecDeque<(u32, u8, Vec<u8>)>,
}
#[derive(PartialEq, Eq, Clone, Copy)]
enum Report {
    New,
    Again,
    Copy,
}
fn remember(list: &mut VecDeque<u32>, token: u32) {
    if list.front() == Some(&token) {
        return;
    }
    list.retain(|&n| n != token);
    list.push_front(token);
    list.truncate(8);
}
impl Packets {
    pub(super) fn receive(&mut self, id: usize, kind: u8, body: &[u8]) -> R<bool> {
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
        if data.is_empty() || data.len() > 2048 {
            return Err("packet bounds".into());
        }
        remember(&mut self.heard, token);
        self.enqueue(token, id as u8, data);
        Ok(data.len() > 200 || !crate::streams::idle(data))
    }

    fn enqueue(&mut self, token: u32, path: u8, data: &[u8]) {
        let limit = self.limit.unwrap_or(crate::streams::CONNECTION as usize);
        // During replacement, data may arrive before the repeated PLACE.
        // Keep the pressure local. Dropped data can be repaired after the
        // host attaches the connection. Tiny packets also need a count cap.
        let stats = &mut self.stats;
        if data.len() > limit.saturating_sub(stats.bytes)
            || self.queue.len() >= crate::streams::RECEIVE_SPAN as usize
        {
            stats.dropped = stats.dropped.saturating_add(1);
            return;
        }
        self.queue.push_back((token, path, data.to_vec()));
        stats.bytes += data.len();
        stats.packets += 1;
        stats.peak_bytes = stats.peak_bytes.max(stats.bytes);
        stats.peak_packets = stats.peak_packets.max(stats.packets);
    }
    fn take(&mut self) -> Option<(u32, u8, Vec<u8>)> {
        let entry = self.queue.pop_front()?;
        self.stats.bytes -= entry.2.len();
        self.stats.packets -= 1;
        Some(entry)
    }
}
impl Session {
    fn policy(&self, id: usize, overhead: usize) -> crate::streams::policy::Policy {
        let mss = self.outbound_max() as usize;
        let path = &self.routes.entries[id].path;
        crate::streams::policy::Policy {
            loss: path.stream_loss,
            reverse: (0, 0),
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
        conn.negotiated_last(self.caps & LAST != 0);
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
        conn.negotiated_last(self.caps & LAST != 0);
        let mut count = 0;
        if self.routes.entries[0].path.pacer.is_none() {
            self.update_stream(conn)?;
            while count < STREAM_BURST {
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
        let (mut ids, limit, stale) = self.routes.stream_paths(now);
        self.refresh_mss();
        conn.follow_limit(self.wire_limit().saturating_sub(overhead))?;
        // A single selected route needs no path list allocation. For
        // multiple paths preserve the original ascending tie-break order.
        let mut next_view = |id: usize| -> R<_> {
            let policy = self.policy(id, overhead);
            let path = &mut self.routes.entries[id].path;
            let (confirmed, bytes) = path.pacer.as_ref().ok_or("unconfigured path")?.flight();
            conn.tunnel_flight(id, confirmed, bytes, path.unconfirmed_since(confirmed));
            let mut view = path
                .pacer
                .as_ref()
                .unwrap()
                .stream_view(id, path, policy, overhead);
            view.stale = stale & (1 << id) != 0;
            Ok(view)
        };
        let mut first = next_view(ids.trailing_zeros() as usize)?;
        ids &= ids - 1;
        let mut multiple;
        let views = if ids == 0 {
            std::slice::from_mut(&mut first)
        } else {
            multiple = Vec::with_capacity(1 + ids.count_ones() as usize);
            multiple.push(first);
            while ids != 0 {
                multiple.push(next_view(ids.trailing_zeros() as usize)?);
                ids &= ids - 1;
            }
            multiple.as_mut_slice()
        };
        let offers = conn.prepare_paths(views, limit, now);
        self.publish_line(conn, now);
        for v in views.iter_mut() {
            let path = &mut self.routes.entries[v.id].path;
            if let Some(p) = &mut path.pacer {
                p.path_action(conn.path_action(v.id), now);
                v.policy.limited = offers[v.id].is_none_or(|n| p.offer(n, now));
                v.budget = p.stream_budget(path.srtt, path.variance, v.budget.overhead);
                conn.path_delivery(v, now);
            }
        }
        let mut burst = routes::Burst::new(sock, peer);
        while count < STREAM_BURST {
            let again = conn.repeat_report();
            let report = if again { Report::Again } else { Report::New };
            let Some(tx) = conn.poll_on(
                views,
                Instant::now(),
                STREAM_BURST - count,
                self.feedback_room(again),
                self.move_room(),
            )?
            else {
                break;
            };
            self.send_stream_on(tx.id, &mut burst, conn.token(), &tx.data, report)?;
            if let Some(gap) = conn.take_pacing_gap(tx.id)
                && let Some(p) = &mut self.routes.entries[tx.id].path.pacer
            {
                p.gap(gap);
            }
            count += 1;
            for (id, data) in tx.copies {
                self.send_stream_on(id, &mut burst, conn.token(), &data, Report::Copy)?;
                count += 1;
            }
        }
        burst.flush(self)?;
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

    pub fn stream_datagrams(&self) -> bool {
        self.caps & (STREAM | DATAGRAM) == STREAM | DATAGRAM
    }
    pub fn separate_datagrams(&self) -> bool {
        self.caps & (STREAM | DATAGRAM | PACKET) == STREAM | DATAGRAM | PACKET
    }
    #[cfg(feature = "transport")]
    pub(crate) fn packet_needs_drive(&self, armed: Option<Instant>) -> bool {
        // Keep the usual flush for coding, queued control and shutdown.
        // A plain synchronous send can still start a delivery or path timer.
        self.fec.is_some()
            || self.along.is_some()
            || !self.replies.is_empty()
            || self.closed()
            || self
                .next_send()
                .is_some_and(|next| armed.is_none_or(|at| next < at))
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
        self.write_stream_datagram(&mut routes::Burst::single(sock, peer), seq, token, id, data)
    }

    #[cfg(feature = "transport")]
    pub(crate) fn send_stream_batch(
        &mut self,
        sock: &UdpSocket,
        peer: SocketAddr,
        seq: &mut u32,
        (token, id): (u32, u64),
        data: &[&[u8]],
        status: Option<&mut [bool]>,
    ) -> R<usize> {
        let mut burst = routes::Burst::new(sock, peer);
        let mut accepted = 0;
        // Wire frames and application datagrams need not be one-to-one.
        // Remember the last queue position required by each complete input.
        // An oversize, failed or unvisited input never gets a position.
        let mut ends = status.as_ref().map(|_| [usize::MAX; STREAM_BURST]);
        let mut failure = None;
        for (index, packet) in data.iter().enumerate() {
            let result = self.write_stream_datagram(&mut burst, *seq, token, id, packet);
            if matches!(&result, Err(e) if e.is::<crate::streams::DatagramTooLarge>()) {
                continue;
            }
            *seq = seq.wrapping_add(1);
            if let Err(err) = result {
                failure = Some(err);
                break;
            }
            if let Some(ends) = &mut ends {
                ends[index] = burst.tail();
            }
            accepted += 1;
        }
        let flushed = burst.flush(self);
        if let (Some(status), Some(ends)) = (status, &ends) {
            burst.report(ends, status);
        }
        flushed?;
        failure.map_or(Ok(accepted), Err)
    }

    pub(super) fn write_stream_datagram(
        &mut self,
        burst: &mut routes::Burst<'_>,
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
            return Err(crate::streams::DatagramTooLarge.into());
        }
        let packet = crate::streams::DatagramPacket::new(token, id, data)?;
        // Go relay/streams.go datagramOf uses Link.Encode directly. The
        // Streams pacer exists even when ordinary UDP pacing is disabled.
        // Rate-controlled flows use the inline negotiation instead.
        let route = self.routes.pick(Instant::now());
        self.refresh_mss();
        let shape = self.shape();
        let len = packet.len();
        if self.along.is_none()
            && self.fec.is_none()
            && let Some(header) = shape.header(len, self.tx.short.then_some(4))
        {
            let size = shape.padded(header + len);
            let frame = self.prepare_data(seq, header, len, size, |p| packet.append(p))?;
            return burst.write_prepared(self, route, frame, true);
        }
        self.emit(burst, seq, &packet.to_vec(), route)
    }
    pub fn streams_available(&self) -> bool {
        self.caps & STREAM != 0
    }
    /// Limit received Streams data awaiting dispatch. By default this
    /// follows the 32 MiB connection window. A smaller limit can bound
    /// memory shared among many candidate sessions. Existing entries
    /// drain normally. Excess arrivals are dropped and counted.
    pub fn set_stream_queue_limit(&mut self, bytes: usize) -> R<()> {
        if !(2048..=crate::streams::CONNECTION as usize).contains(&bytes) {
            return Err("Streams queue limit must be 2048..=33554432 bytes".into());
        }
        self.streams.limit = Some(bytes);
        Ok(())
    }
    pub fn stream_queue_stats(&self) -> StreamQueueStats {
        self.streams.stats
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
        self.streams.take()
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
    // A trial size learned on the previous link may be smaller than
    // a half of a packet already coded. Only that backlog can use the
    // permanent envelope while the new path rechecks its reach.
    pub(super) fn repair_limit(&self) -> usize {
        self.link
            .shape(self.link.limit().into(), self.overhead())
            .limit
            .saturating_sub(self.overhead() + 7)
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
        let mut burst = routes::Burst::new(sock, peer);
        self.send_stream_on(id, &mut burst, token, data, Report::New)?;
        burst.flush(self)
    }
    fn untold(&self, id: usize) -> bool {
        let r = &self.routes.entries[id].stats;
        r.bytes > r.told.map_or(0, |(_, n)| n)
    }
    fn report_mask(&mut self, path: usize, again: bool) -> u16 {
        let enabled = self.every.is_some_and(|(_, period)| !period.is_zero());
        let mut news = 0;
        let mut owed = 0;
        for (id, route) in self.routes.entries.iter().enumerate() {
            let stats = &route.stats;
            if stats.requested {
                owed |= 1 << id;
            }
            if self.untold(id) && (id == path || route.data_at >= stats.told.map(|(t, _)| t)) {
                news |= 1 << id;
            }
        }
        if !enabled {
            return owed;
        }
        if again {
            news |= self.streams.retold;
        } else {
            self.streams.retold = news;
        }
        news | owed
    }
    fn feedback_room(&self, again: bool) -> usize {
        let scheduled = self.every.is_some_and(|(_, period)| !period.is_zero());
        let mut count = 0;
        let mut bitmap = self.along.is_some();
        for (id, r) in self.routes.entries.iter().enumerate() {
            if r.stats.requested
                || scheduled && (self.untold(id) || again && self.streams.retold & (1 << id) != 0)
            {
                count += 1;
                bitmap |= r.stats.probe;
            }
        }
        // Owed reserves space for a map on every path when probing.
        // Encoding still includes maps only for paths that need them.
        reserved(count, self.caps & BRIEF != 0, bitmap)
    }

    fn send_stream_on(
        &mut self,
        id: usize,
        burst: &mut routes::Burst<'_>,
        token: u32,
        data: &[u8],
        report: Report,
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
        // Select reports before padding. Short headers cannot carry
        // padding inside the data. A size exclusion can therefore change
        // the choice of header after adding a report.
        let mut selected = 0u16;
        let mut fields = 0;
        let mut fallback = false;
        if report != Report::Copy && data[0] == 0 {
            let mask = self.report_mask(id, report == Report::Again);
            let ids =
                std::iter::once(id).chain((0..self.routes.entries.len()).filter(|&i| i != id));
            for reported in ids {
                if mask & (1 << reported) == 0 {
                    continue;
                }
                let stats = &mut self.routes.entries[reported].stats;
                let len = report_size(self.caps & BRIEF != 0, self.along.is_some() || stats.probe);
                if let Some(h) = shape.header(data.len() + fields + len + 2, short.then_some(2)) {
                    header = Some(h);
                    selected |= 1 << reported;
                    fields += len;
                    stats.requested = false;
                } else {
                    stats.requested = true;
                    fallback = true;
                }
            }
        }
        let trailer = if fields == 0 { 0 } else { fields + 2 };
        let prefix = if header == Some(2) { 2 } else { 7 };
        let size = shape.padded(prefix + data.len() + trailer);
        let mut frame = self.start_packet(size)?;
        let offset = frame.len();
        if prefix == 2 {
            frame.extend([19, token as u8]);
        } else {
            frame.push(15);
            frame.extend((data.len() as u16).to_be_bytes());
            frame.extend(token.to_be_bytes());
        }
        frame.extend_from_slice(data);
        frame.resize(offset + size - trailer, 0);
        if selected != 0 {
            frame[offset] |= 128;
            let start = frame.len();
            while selected != 0 {
                let reported = selected.trailing_zeros() as usize;
                selected &= selected - 1;
                let (tag, value) = self.report_value(reported);
                frame.extend([tag, value.len() as u8]);
                frame.extend(value);
            }
            debug_assert_eq!(frame.len() - start, fields);
            frame.extend((fields as u16).to_be_bytes());
        }
        if fallback {
            burst.flush(self)?;
            self.answer(burst.sock, burst.peer)?;
        }
        burst.write_prepared(
            self,
            id,
            frame,
            report != Report::Copy && crate::streams::carries(data),
        )?;
        remember(&mut self.streams.sent, token);
        Ok(())
    }
}

#[test]
fn separate_datagrams_use_the_packet_route_without_ordinary_udp_credit() {
    let (mut a, mut b) = migration::streams_pair();
    a.enable_cc();
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let dst = UdpSocket::bind("127.0.0.1:0").unwrap();
    dst.set_read_timeout(Some(std::time::Duration::from_secs(1)))
        .unwrap();
    let peer = dst.local_addr().unwrap();
    a.caps |= DATAGRAM;
    assert!(
        a.send_stream_datagram(&socket, peer, 0, 3, 129, b"hello")
            .is_err()
    );
    a.caps |= PACKET;
    a.send_stream_datagram(&socket, peer, 0, 3, 129, b"hello")
        .unwrap();
    let mut buf = [0; 2048];
    let n = dst.recv(&mut buf).unwrap();
    let app = b"\x01\0\0\0\x03\x81\x01hello".to_vec();
    assert_eq!(b.receive(&buf[..n]).unwrap(), [(0, app)]);
    assert_eq!(a.datagram_stats().pending, 0);
    assert_eq!(a.datagram_stats().emitted, 0);
    assert_eq!(
        a.routes.entries[0].path.pacer.as_ref().unwrap().flight().1,
        n
    );
    a.send_to(&socket, peer, 1, b"paced").unwrap();
    let stats = a.datagram_stats();
    assert_eq!(stats.emitted + stats.pending as u64, 1);
}

#[test]
fn require_known_token() {
    let mut packets = Packets::default();
    assert!(packets.receive(3, 19, &[1, 5]).is_err());
    remember(&mut packets.sent, 0x101);
    packets.receive(3, 19, &[1, 5]).unwrap();
    assert_eq!(packets.take(), Some((0x101, 3, vec![5])));
    assert!(packets.receive(3, 15, &[0, 2, 0, 0, 0, 0, 1]).is_err());
}

#[test]
fn owed_trace() {
    for i in 0..1024usize {
        let mask = if i % 29 == 0 {
            0u16
        } else {
            (i * 37073 + 31415) as u16
        };
        let n = reserved(mask.count_ones() as usize, i % 2 == 1, i % 4 >= 2);
        println!("owed {i} {n}");
    }
}

#[test]
fn prepared_datagrams_preserve_payload_padding_and_feedback() {
    for short in [false, true] {
        let (mut a, mut b) = migration::streams_pair();
        a.tx.short = short;
        b.rx.short = short;
        a.caps |= PACKET | DATAGRAM | BRIEF;
        a.configure_profile(
            Sizes {
                low: 390,
                high: 530,
                largest: 1100,
            },
            false,
        )
        .unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        let addr = rx.local_addr().unwrap();
        let seq = 0x12345678u32;
        let mut buf = [0; 1200];
        let width = if short { 4 } else { 7 };
        for size in [389usize, 390, 530, 531, 1100] {
            // The version, token and nine-byte flow ID take 14 bytes.
            let body = vec![0x33; size - a.overhead() - width - 14];
            let mut expected = vec![1, 0, 0, 0, 3];
            expected.extend([0xff; 8]);
            expected.push(0x7f);
            expected.extend(&body);
            let stats = &mut a.routes.entries[0].stats;
            stats.packets = 1;
            stats.request(Instant::now(), false);
            a.send_stream_datagram(&tx, addr, seq, 3, i64::MAX as u64, &body)
                .unwrap();
            let n = rx.recv(&mut buf).unwrap();
            assert!(n <= 1100 && !(390..=530).contains(&n));
            let plain = b.rx.open(&buf[..n]).unwrap();
            let packet = decode(&plain).unwrap();
            if short && !(390..=530).contains(&size) {
                let Frame::Other { kind: 20, body } = packet.frame else {
                    panic!("expected short DATA")
                };
                assert_eq!(body[..3], seq.to_be_bytes()[1..]);
                assert_eq!(body[3..], expected);
            } else {
                assert_eq!(
                    packet.frame,
                    Frame::Data {
                        seq,
                        payload: &expected
                    }
                );
            }
            let room = !matches!(size, 389 | 1100);
            assert_eq!(packet.fields.iter().any(|f| f.tag == 5), room);
            assert_eq!(a.routes.entries[0].stats.requested, !room);
        }
    }
}

#[test]
fn separate_datagrams_keep_the_same_prefix_through_fragmentation_and_fec() {
    for fec in [false, true] {
        let (mut a, mut b) = migration::streams_pair();
        a.caps |= PACKET | DATAGRAM;
        a.configure_link(948, false).unwrap();
        if fec {
            a.enable_fec();
            b.enable_fec();
        }
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        let addr = rx.local_addr().unwrap();
        for id in [0, 1 << 63] {
            assert!(a.send_stream_datagram(&tx, addr, 8, 7, id, b"").is_err());
        }
        let data = vec![0x32; 2400];
        a.send_stream_datagram(&tx, addr, 9, 7, 128, &data).unwrap();
        let mut buf = [0; 2048];
        let mut expected = b"\x01\0\0\0\x07\x80\x01".to_vec();
        expected.extend_from_slice(&data);
        let mut received = vec![];
        for _ in 0..16 {
            let n = rx.recv(&mut buf).unwrap();
            assert!(n <= 948);
            received = b.receive(&buf[..n]).unwrap();
            if !received.is_empty() {
                break;
            }
        }
        assert_eq!(received, [(9, expected)]);
    }
}

#[test]
fn prepared_streams_keep_the_header_outside_the_feedback_budget() {
    for short in [false, true] {
        let (mut a, mut b) = migration::streams_pair();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        let token = 0x12345;
        a.tx.short = short;
        b.rx.short = short;
        remember(&mut a.streams.heard, token);
        a.configure_profile(
            Sizes {
                low: 390,
                high: 530,
                largest: 1100,
            },
            false,
        )
        .unwrap();
        let mut buf = [0; 1200];
        // The excluded interval includes both endpoints. The last byte
        // before it and the configured cap leave no space for feedback.
        for size in [389usize, 1100, 390, 530, 531] {
            let width = if short { 2 } else { 7 };
            let data = vec![0; size - a.overhead() - width];
            a.send_stream_packet(&tx, rx.local_addr().unwrap(), token, &data)
                .unwrap();
            let n = rx.recv(&mut buf).unwrap();
            if matches!(size, 389 | 1100) {
                assert_eq!(n, size);
            } else {
                assert!((531..=1100).contains(&n));
            }
            let plain = b.rx.open(&buf[..n]).unwrap();
            let expected_short = short && !(390..=530).contains(&size);
            assert_eq!(plain[0] & 63, if expected_short { 19 } else { 15 });
            let header = if expected_short { 2 } else { 7 };
            assert_eq!(&plain[header..header + data.len()], data);
            if !expected_short {
                assert_eq!(
                    usize::from(u16::from_be_bytes([plain[1], plain[2]])),
                    data.len()
                );
            }
            decode(&plain).unwrap();
        }
    }
}

#[test]
fn padded_stream_packet_can_report_two_paths_without_padding_inside_the_token() {
    use std::time::Duration;
    let (mut a, mut b) = migration::streams_pair();
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let dst = UdpSocket::bind("127.0.0.1:0").unwrap();
    dst.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    a.configure_profile(
        Sizes {
            largest: 1100,
            low: 390,
            high: 530,
        },
        false,
    )
    .unwrap();
    let token = 0x12345;
    remember(&mut a.streams.heard, token);
    a.tx.short = true;
    a.every = Some((1, Duration::from_millis(250)));
    a.routes.entries.resize_with(2, Default::default);
    a.caps |= BRIEF;
    for (i, r) in a.routes.entries.iter_mut().enumerate() {
        r.stats.bytes = 127;
        r.stats.packets = 1;
        r.stats.probe = i == 1;
    }
    assert_eq!(a.feedback_room(false), 72);
    let data = vec![0; 349];
    a.send_stream_packet(&socket, dst.local_addr().unwrap(), token, &data)
        .unwrap();
    let mut buf = [0u8; 1200];
    let n = dst.recv(&mut buf).unwrap();
    // Pad the envelope through the forbidden range. The outstanding
    // report interval then rides with the two path delivery fields.
    assert_eq!(n, 531 + 8);
    let plain = b.rx.open(&buf[..n]).unwrap();
    let packet = decode(&plain).unwrap();
    assert!(
        packet
            .fields
            .iter()
            .any(|f| f.tag == 0x17 && f.value.len() == 6)
    );
    assert_eq!(a.feedback_room(false), 0);
    let Frame::Other { kind: 15, body } = packet.frame else {
        panic!("expected length-bearing frame")
    };
    b.streams.receive(0, 15, body).unwrap();
    assert_eq!(b.take_stream_packet(), Some((token, data)));
    let reports: Vec<_> = packet
        .fields
        .iter()
        .filter(|f| f.tag == 5)
        .map(|f| (f.value[0], f.value.len()))
        .collect();
    assert_eq!(reports, [(0, 17), (1, 33)]);
}

#[test]
fn queue_trace() {
    let mut q = Packets::default();
    let data = [9u8; 2048];
    for i in 0..4096usize {
        let n = 1 + (i * 709 % 2048);
        let limit = if i < 880 {
            600_000
        } else {
            4096 + i * 345 % 15623
        };
        q.limit = Some(limit);
        q.enqueue(1, 0, &data[..n]);
        println!("inbox {i} {} {}", q.stats.packets, q.stats.bytes);
        if i >= 880 && i % 41 == 0 {
            while q.take().is_some() {}
            assert_eq!(q.stats.bytes, 0);
            assert_eq!(q.stats.packets, 0);
        }
    }
    assert!(q.stats.peak_packets > 256);
    assert!(q.stats.dropped > 0);
    assert!(q.stats.peak_bytes <= 600_000);
}
#[test]
fn overflow_keeps_the_first_packet_and_releases_capacity_after_dispatch() {
    let mut q = Packets {
        limit: Some(2048),
        ..Default::default()
    };
    remember(&mut q.sent, 5);
    q.receive(2, 19, &[5; 2049]).unwrap();
    q.receive(3, 19, &[5, 6]).unwrap();
    assert_eq!(q.stats.dropped, 1);
    assert_eq!(q.take().unwrap(), (5, 2, vec![5; 2048]));
    q.receive(3, 19, &[5, 7]).unwrap();
    assert_eq!(q.take().unwrap(), (5, 3, vec![7]));
    assert!(q.receive(2, 19, &[5; 2050]).is_err());
}

#[test]
fn mask_trace() {
    let (mut s, _) = migration::streams_pair();
    s.routes
        .entries
        .resize_with(crate::auth::PATHS, routes::Route::default);
    let t = Instant::now();
    for i in 0..2048usize {
        s.every = Some((1, std::time::Duration::from_millis((i % 5) as u64)));
        for (id, r) in s.routes.entries.iter_mut().enumerate() {
            let x = (i * 37 + id * 71) % 83;
            r.stats.bytes = 4;
            r.stats.told = Some((t + std::time::Duration::from_millis(3), (3 + x % 2) as u64));
            r.data_at = Some(t + std::time::Duration::from_millis((x % 7) as u64));
            r.stats.requested = (i * 123 + 21) & (1 << id) != 0;
        }
        let mask = s.report_mask(i % 16, i % 3 != 0);
        println!("mask {i} {mask} {}", s.streams.retold);
    }
}

#[cfg(feature = "transport")]
#[test]
fn synchronous_packets_only_advance_an_armed_deadline() {
    let (_, mut session) = migration::streams_pair();
    session.routes.entries[0].stats.wait = Some(Instant::now());
    let due = session.next_send().unwrap();
    assert!(session.packet_needs_drive(None));
    assert!(session.packet_needs_drive(Some(due + std::time::Duration::from_secs(1))));
    assert!(!session.packet_needs_drive(Some(due)));
    let early = due - std::time::Duration::from_millis(1);
    assert!(!session.packet_needs_drive(Some(early)));
    session.enable_fec();
    assert!(session.packet_needs_drive(Some(early)));
}
