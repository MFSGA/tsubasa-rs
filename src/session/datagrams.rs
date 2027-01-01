//! UDP delivery and pacing across the active path set. The socket owner
//! can service control traffic and the receive side during pacing waits.
use super::*;
use std::{collections::VecDeque, time::Duration};

pub(super) type Message<'a> = (u32, Cow<'a, [u8]>);

// A direct DATA message may borrow the decrypted datagram. Reassembly
// and repair can complete other messages whose storage must outlive
// the decoder. Always deliver the direct message first.
#[derive(Default)]
pub(crate) struct Datagrams<'a> {
    pub(super) first: Option<Message<'a>>,
    rest: Vec<(u32, Vec<u8>)>,
}
impl Datagrams<'_> {
    pub(crate) fn messages(&self) -> impl Iterator<Item = &[u8]> {
        self.first
            .iter()
            .map(|(_, bytes)| bytes.as_ref())
            .chain(self.rest.iter().map(|(_, bytes)| bytes.as_slice()))
    }
    pub(super) fn into_owned(mut self) -> Vec<(u32, Vec<u8>)> {
        if let Some((seq, data)) = self.first {
            self.rest.insert(0, (seq, data.into_owned()));
        }
        self.rest
    }
    pub(super) fn append(&mut self, item: Option<Message<'_>>) {
        if let Some((seq, data)) = item {
            self.rest.push((seq, data.into_owned()));
        }
    }
}

impl From<Vec<(u32, Vec<u8>)>> for Datagrams<'_> {
    fn from(rest: Vec<(u32, Vec<u8>)>) -> Self {
        Self { first: None, rest }
    }
}

const MAX_WAIT: Duration = Duration::from_millis(50);
const QUEUE: usize = 256;

#[derive(Debug, Default, Clone, Copy)]
pub struct DatagramStats {
    /// Application writes emitted through the ordinary paced UDP path.
    pub emitted: u64,
    pub payload_bytes: u64,
    /// Includes tunnel envelopes, fragmentation and synchronous repairs.
    pub wire_bytes: u64,
    /// Writes held by pacing, including those over the maximum delay.
    pub held: u64,
    pub dropped: u64,
    pub pending: usize,
}

#[derive(Default)]
struct Credit {
    tokens: f64,
    at: Option<Instant>,
}

#[derive(Clone, Copy)]
struct Wait {
    rate: f64,
    until: Instant,
}
enum Plan {
    Send,
    Hold(Wait),
    Drop,
}
impl Credit {
    fn plan(&mut self, now: Instant, rate: f64, n: usize) -> Plan {
        if rate <= 0. {
            return Plan::Send;
        }
        let elapsed = now
            .saturating_duration_since(self.at.replace(now).unwrap_or(now))
            .as_secs_f64();
        let depth = (0.002 * rate).min(65536.).max(n as f64);
        self.tokens = (self.tokens + elapsed * rate).min(depth);
        if self.tokens >= n as f64 {
            self.tokens -= n as f64;
            return Plan::Send;
        }
        let duration = Duration::from_nanos(((n as f64 - self.tokens) / rate * 1e9) as u64);
        if duration > MAX_WAIT {
            return Plan::Drop;
        }
        Plan::Hold(Wait {
            rate,
            until: now + duration,
        })
    }
    fn release(&mut self, now: Instant, rate: f64, n: usize) {
        let elapsed = now.saturating_duration_since(self.at.replace(now).unwrap_or(now));
        self.tokens += rate * elapsed.as_secs_f64() - n as f64;
    }
    fn spend(&mut self, payload: usize, wire: usize) {
        self.tokens -= wire.saturating_sub(payload) as f64;
    }
}

struct Write {
    seq: u32,
    body: Vec<u8>,
    at: Instant,
}
#[derive(Default)]
pub(super) struct Outgoing {
    credit: Credit,
    queue: VecDeque<Write>,
    parked: Option<(Wait, usize)>,
    pub wire: u64,
    stats: DatagramStats,
}

impl Outgoing {
    pub fn begin(&mut self, now: Instant) {
        self.credit.at.get_or_insert(now);
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.parked
            .map(|(wait, _)| wait.until)
            .or_else(|| self.queue.front().map(|m| m.at))
    }
    fn pop<'a>(&mut self, fresh: &mut Option<Message<'a>>) -> Message<'a> {
        if let Some(msg) = self.queue.pop_front() {
            (msg.seq, Cow::Owned(msg.body))
        } else {
            fresh.take().unwrap()
        }
    }
    pub fn push(&mut self, seq: u32, data: &[u8], now: Instant) {
        if self.queue.len() >= QUEUE {
            self.stats.dropped += 1;
            return;
        }
        self.queue.push_back(Write {
            seq,
            body: data.to_vec(),
            at: now,
        });
    }
}

impl Session {
    /// Ordinary UDP with CC only. Separate from Streams coding counters.
    pub fn datagram_stats(&self) -> DatagramStats {
        DatagramStats {
            pending: self.outgoing.queue.len(),
            ..self.outgoing.stats
        }
    }
    fn offer_udp(&mut self, id: usize, now: Instant) -> f64 {
        let mut sum = Some(0.);
        for (i, r) in self.routes.entries.iter_mut().enumerate() {
            if (i == id || r.open && r.active)
                && let Some(p) = &mut r.path.pacer
            {
                p.datagram_offer(r.path.srtt, now);
                sum = sum.zip(p.udp_rate(r.path.srtt)).map(|(a, b)| a + b);
            }
        }
        sum.unwrap_or_default()
    }
    fn held_udp(&mut self, id: usize, now: Instant) {
        for (i, r) in self.routes.entries.iter_mut().enumerate() {
            if (i == id || r.open && r.active)
                && let Some(p) = &mut r.path.pacer
            {
                p.held(now);
            }
        }
    }
    pub(super) fn flush_datagrams(
        &mut self,
        sock: &UdpSocket,
        peer: SocketAddr,
        fresh: &mut Option<Message<'_>>,
    ) -> R<()> {
        debug_assert!(fresh.is_none() || self.outgoing.queue.is_empty());
        while let Some(n) = self
            .outgoing
            .queue
            .front()
            .map(|m| m.body.len())
            .or_else(|| fresh.as_ref().map(|(_, data)| data.len()))
        {
            let now = Instant::now();
            let id = if let Some((wait, id)) = self.outgoing.parked {
                if now < wait.until {
                    break;
                }
                self.outgoing.parked = None;
                self.outgoing.credit.release(now, wait.rate, n);
                self.held_udp(id, now);
                let r = &self.routes.entries[id];
                if r.open && r.active && !r.silent(now) {
                    id
                } else {
                    self.routes.pick(now)
                }
            } else {
                let id = self.routes.pick(now);
                self.refresh_mss();
                let rate = self.offer_udp(id, now);
                match self.outgoing.credit.plan(now, rate, n) {
                    Plan::Hold(wait) => {
                        self.outgoing.stats.held += 1;
                        self.outgoing.parked = Some((wait, id));
                        if wait.until > now {
                            break;
                        }
                        continue;
                    }
                    Plan::Drop => {
                        self.held_udp(id, now);
                        self.outgoing.pop(fresh);
                        self.outgoing.stats.dropped += 1;
                        self.outgoing.stats.held += 1;
                        continue;
                    }
                    Plan::Send => id,
                }
            };
            let (seq, body) = self.outgoing.pop(fresh);
            let before = self.outgoing.wire;
            let res = self.emit(&mut routes::Burst::single(sock, peer), seq, &body, id);
            let wire = self.outgoing.wire - before;
            self.outgoing.credit.spend(n, wire as usize);
            self.outgoing.stats.wire_bytes += wire;
            res?;
            self.outgoing.stats.emitted += 1;
            self.outgoing.stats.payload_bytes += n as u64;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_earlier_control_error_preserves_paced_payload_and_order() {
        let (mut client, _) = migration::streams_pair();
        client.enable_cc();
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = sock.local_addr().unwrap();
        for seq in 1..=2 {
            client.replies.push(vec![0; 65536]);
            let mut payload = [seq as u8; 32];
            assert!(client.send_to(&sock, peer, seq, &payload).is_err());
            payload.fill(0);
        }
        assert_eq!(client.datagram_stats().pending, 2);
        for seq in 1..=2 {
            let (number, bytes) = client.outgoing.pop(&mut None);
            assert_eq!(number, seq);
            assert_eq!(bytes.as_ref(), &[seq as u8; 32]);
        }
    }

    #[test]
    fn prepared_data_matches_the_wire_encoder_across_sequence_wrap_and_padding() {
        let (mut client, mut server) = migration::streams_pair();
        for seq in [0, 1, 0xff_ffff, 0x100_0000, u32::MAX] {
            for n in [0, 1, 127, 512, 1200] {
                let payload = vec![seq as u8; n];
                for (header, pad) in [(4, 0), (7, 0), (7, 37)] {
                    let size = header + n + pad;
                    let packet = client
                        .prepare_data(seq, header, n, size, |p| p.extend_from_slice(&payload))
                        .unwrap();
                    let mut expected = if header == 4 {
                        let mut body = vec![20];
                        body.extend_from_slice(&seq.to_be_bytes()[1..]);
                        body.extend_from_slice(&payload);
                        body
                    } else {
                        encode(&Packet {
                            frame: Frame::Data {
                                seq,
                                payload: &payload,
                            },
                            report_requested: false,
                            fields: vec![],
                        })
                        .unwrap()
                    };
                    expected.resize(size, 0);
                    assert_eq!(&packet[client.tx.header_len()..], expected);
                    let (wire, _) = client.tx.seal_prepared(0, packet).unwrap();
                    let decoded = server.receive(&wire).unwrap();
                    assert_eq!(decoded.len(), 1);
                    assert_eq!(decoded[0].1, payload);
                    if header == 7 {
                        assert_eq!(decoded[0].0, seq);
                    }
                }
            }
        }
    }

    #[test]
    fn socket_views_borrow_only_direct_data_and_preserve_delivery_order() {
        let (mut client, mut server) = migration::streams_pair();
        server.along = Some(Default::default());
        for packet in [
            &[1u8, 0, 1, 0, 0, 0, 7, 42][..],
            &[20, 0, 0, 7, 42],
            &[23, 0, 0, 0, 20, 0, 0, 7, 42],
        ] {
            let mut wire = client.tx.seal(packet).unwrap();
            let range = wire.as_ptr_range();
            let mut view = server.receive_view(Input::Socket(&mut wire), None).unwrap();
            let Some((7, Cow::Borrowed(raw))) = view.first else {
                panic!("expected direct message")
            };
            assert!(range.contains(&raw.as_ptr()));
            let repair = vec![13, 37];
            view.append(Some((3, Cow::Borrowed(&repair))));
            drop(repair);
            assert_eq!(
                view.messages().collect::<Vec<_>>(),
                [&[42][..], &[13, 37][..]]
            );
            let owned = view.into_owned();
            wire.fill(0);
            assert_eq!(owned, [(7, vec![42]), (3, vec![13, 37])]);
        }
        let packet = client.tx.seal(&[20, 0, 0, 9, 15]).unwrap();
        let original = packet.clone();
        assert_eq!(server.receive(&packet).unwrap(), [(9, vec![15])]);
        assert_eq!(packet, original);
    }

    #[test]
    fn credit_trace() {
        let mut now = Instant::now();
        let mut c = Credit {
            at: Some(now),
            tokens: 0.,
        };
        for i in 0..1024 {
            let rate = [0., 19_300., 72_580., 541_190., 1.5e6, 13e6, 200e6, 5e6][i % 8];
            let n = [0, 1, 75, 588, 1174, 1400, 4901, 65507, 32768][(i / 8) % 9];
            now += Duration::from_nanos((i * 1254937 % 4500000) as u64);
            let mut held = false;
            let mut drop = false;
            let mut delay = 0;
            match c.plan(now, rate, n) {
                Plan::Hold(w) => {
                    held = true;
                    delay = (w.until - now).as_nanos();
                    now = w.until;
                    c.release(now, rate, n);
                }
                Plan::Drop => {
                    held = true;
                    drop = true
                }
                Plan::Send => {}
            }
            if !drop {
                c.spend(n, n + 22 + i * 159 % 1632);
            }
            println!(
                "pace {i} {held} {drop} {delay} {}",
                (c.tokens * 1000.).round() as i64
            );
        }
    }

    #[test]
    fn cap_pending_writes_and_repay_wire_cost_once() {
        let now = Instant::now();
        let mut queue = Outgoing::default();
        queue.begin(now);
        for seq in 0..300 {
            queue.push(seq, &[1; 12], now);
        }
        assert_eq!(queue.stats.dropped, 44);
        assert_eq!(queue.queue.len(), QUEUE);
        assert_eq!(queue.queue.front().unwrap().seq, 0);
        assert_eq!(queue.deadline(), Some(now));

        let c = &mut queue.credit;
        assert!(matches!(c.plan(now, 1000., 51), Plan::Drop));
        let Plan::Hold(w) = c.plan(now, 1000., 50) else {
            panic!()
        };
        assert_eq!(w.until, now + MAX_WAIT);
        c.release(w.until, w.rate, 50);
        c.spend(50, 66);
        let Plan::Hold(w2) = c.plan(w.until, 1000., 9) else {
            panic!()
        };
        assert_eq!(w2.until, w.until + MAX_WAIT / 2);
        c.release(w2.until, w2.rate, 9);
        assert_eq!(c.tokens, 0.);
    }
}
