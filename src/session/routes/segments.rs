//! Linux UDP segmentation for an already sealed, single-path Streams burst.
//! See Go relay/batch.go, relay/runs.go and link/after.go.
use super::*;
use nix::sys::socket::{ControlMessage, MsgFlags, SockaddrStorage, sendmsg};
use std::{io::IoSlice, os::fd::AsRawFd};

#[derive(Default)]
pub(super) struct State {
    confirmed: bool,
    failures: u8,
    trial: Option<Trial>,
}

struct Trial {
    probe: u64,
    first: u64,
    last: u64,
    sent: Instant,
}

impl State {
    fn enabled(&self, client: bool, probed: bool, now: Instant) -> bool {
        self.failures < 3
            && (!client
                || self.confirmed
                || (probed
                    && self.trial.as_ref().is_none_or(|q| {
                        now.saturating_duration_since(q.sent) >= Duration::from_secs(1)
                    })))
    }

    pub(super) fn report(&mut self, value: &[u8]) {
        let Some(q) = &self.trial else { return };
        let map = calibration::arrival_bitmap(value);
        if map == 0 {
            return;
        }
        let high = u64::from_be_bytes(value[1..9].try_into().unwrap());
        if high < q.probe || high - q.probe >= 64 {
            return;
        }
        // Bit zero is the highest packet in this report. Acknowledging
        // the question itself does not prove any segment arrived.
        if (q.first..=q.last).any(|n| high - n < 128 && map & (1 << (high - n)) != 0) {
            self.confirmed = true;
        } else {
            self.failures += 1;
        }
        self.trial = None;
    }
}

// A UDP_SEGMENT run is a fixed stride with at most one short final
// datagram. Tiny feedback packets and MTU changes break a run.
fn run(packets: &[Sealed], small_replies: bool) -> usize {
    let size = packets[0].wire.len();
    // Multiple UDP flows can contribute short, equal-sized data frames
    // to the same server reply burst. Limit this path to eight frames
    // (under 8 KiB) and never absorb a shorter packet or feedback.
    if small_replies && (128..1000).contains(&size) && packets[0].carries {
        return packets
            .iter()
            .take(8)
            .take_while(|p| p.carries && p.wire.len() == size)
            .count();
    }
    let mut total = size;
    let mut count = 1;
    if size >= 1000 {
        for next in packets.iter().take(64).skip(1) {
            let n = next.wire.len();
            if n < 1000 || n > size || total + n > 65000 {
                break;
            }
            total += n;
            count += 1;
            if n < size {
                break;
            }
        }
    }
    count
}

fn send_run(sock: &UdpSocket, peer: SocketAddr, packets: &[Sealed]) -> nix::Result<usize> {
    let mut slices = [IoSlice::new(&[]); 64];
    for (dst, packet) in slices.iter_mut().zip(packets) {
        *dst = IoSlice::new(&packet.wire);
    }
    let stride = packets[0].wire.len() as u16;
    sendmsg(
        sock.as_raw_fd(),
        &slices[..packets.len()],
        &[ControlMessage::UdpGsoSegments(&stride)],
        MsgFlags::empty(),
        Some(&SockaddrStorage::from(peer)),
    )
}

pub(super) fn transmit(
    session: &mut Session,
    sock: &UdpSocket,
    peer: SocketAddr,
    packets: &[Sealed],
    now: Instant,
    replies: bool,
) -> (usize, Option<(u64, u64)>) {
    let state = &mut session.routes.entries[0].segments;
    if !state.enabled(
        session.initiator,
        session.caps & calibration::PROBED != 0,
        now,
    ) {
        return (burst::send_many(sock, peer, packets), None);
    }
    let small_replies = replies && !session.initiator;
    let mut sent = 0;
    let mut trial = None;
    while sent < packets.len() {
        let tail = &packets[sent..];
        let n = run(tail, small_replies);
        if n == 1 {
            let count = (1..tail.len())
                .find(|&i| run(&tail[i..], small_replies) > 1)
                .unwrap_or(tail.len());
            let done = burst::send_many(sock, peer, &tail[..count]);
            sent += done;
            if done < count {
                break;
            }
        } else if let Err(error) = send_run(sock, peer, &tail[..n]) {
            use nix::errno::Errno;
            if matches!(
                error,
                Errno::EIO | Errno::EINVAL | Errno::EOPNOTSUPP | Errno::ENOPROTOOPT
            ) {
                state.failures = 3;
                trial = None;
            }
            // Keep any successful prefix. Ordinary datagrams still get
            // individual EMSGSIZE handling if the route MTU shrank.
            sent += burst::send_many(sock, peer, tail);
            break;
        } else {
            if session.initiator && !state.confirmed && trial.is_none() {
                trial = Some((tail[0].ctr, tail[n - 1].ctr));
            }
            sent += n;
        }
    }
    (sent, trial)
}

pub(super) fn ask(
    session: &mut Session,
    sock: &UdpSocket,
    peer: SocketAddr,
    range: (u64, u64),
) -> R<()> {
    let pkt = session.seal_for_send(0, calibration::delivery_probe(session.overhead()), false)?;
    let probe = pkt.ctr;
    session.send_one(0, sock, peer, pkt)?;
    session.routes.entries[0].segments.trial = Some(Trial {
        probe,
        first: range.0,
        last: range.1,
        sent: Instant::now(),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packets(sizes: &[usize]) -> Vec<Sealed> {
        sizes
            .iter()
            .enumerate()
            .map(|(i, &n)| Sealed {
                wire: vec![i as u8; n],
                ctr: i as u64,
                frame: calibration::SentFrame::new(&[15]),
                carries: true,
            })
            .collect()
    }

    #[test]
    fn grouping_keeps_short_tails_and_respects_the_kernel_limit() {
        assert_eq!(run(&packets(&[999, 999]), false), 1);
        assert_eq!(run(&packets(&[1200, 1200, 1000, 1000]), false), 3);
        assert_eq!(run(&packets(&[1200, 999, 1000]), false), 1);
        assert_eq!(run(&packets(&[1000, 1001]), false), 1);
        assert_eq!(run(&packets(&[1000; 65]), false), 64);
        assert_eq!(run(&packets(&[1300; 64]), false), 50);
        assert_eq!(run(&packets(&[1452; 64]), false), 44);
    }

    #[test]
    fn small_server_replies_require_equal_data_frames() {
        assert_eq!(run(&packets(&[127; 2]), true), 1);
        assert_eq!(run(&packets(&[128; 9]), true), 8);
        assert_eq!(run(&packets(&[128; 9]), false), 1);
        assert_eq!(run(&packets(&[999, 999, 998]), true), 2);
        assert_eq!(run(&packets(&[128, 129, 129]), true), 1);
        assert_eq!(run(&packets(&[1000, 999, 999]), true), 1);
        let mut mixed = packets(&[200; 4]);
        mixed[2].carries = false;
        assert_eq!(run(&mixed, true), 2);
        assert_eq!(run(&mixed[2..], true), 1);
    }

    fn report(n: u64, map: u128) -> [u8; 53] {
        let mut b = [0; 53];
        b[1..9].copy_from_slice(&n.to_be_bytes());
        b[37..45].copy_from_slice(&(map as u64).to_be_bytes());
        b[45..].copy_from_slice(&((map >> 64) as u64).to_be_bytes());
        b
    }

    #[test]
    fn feedback_only_confirms_segments_inside_the_trial() {
        let now = Instant::now();
        let mut s = State::default();
        assert!(s.enabled(false, false, now));
        assert!(!s.enabled(true, false, now));
        assert!(s.enabled(true, true, now));
        let first = 1 << 63;
        s.trial = Some(Trial {
            first,
            last: first + 63,
            probe: first + 64,
            sent: now,
        });
        for value in [
            report(first + 63, 1),
            report(first + 64, 0),
            report(first + 128, u128::MAX),
        ] {
            s.report(&value);
            assert!(!s.enabled(true, true, now));
            assert_eq!(s.failures, 0);
            assert!(s.trial.is_some());
        }
        assert!(s.enabled(true, true, now + Duration::from_secs(1)));
        s.report(&report(first + 127, 1 << 127 | 1));
        assert!(s.confirmed);
        assert!(s.enabled(true, true, now));
        assert!(s.trial.is_none());
    }

    #[test]
    fn three_confirmed_misses_disable_segmentation() {
        let now = Instant::now();
        let mut s = State::default();
        for n in [0, 100, 200] {
            assert!(s.enabled(true, true, now));
            s.trial = Some(Trial {
                first: n,
                last: n + 7,
                probe: n + 10,
                sent: now,
            });
            // Later unsegmented data and the probe itself arrived.
            s.report(&report(n + 11, 0b1111));
            assert!(!s.confirmed);
        }
        assert!(!s.enabled(true, true, now + Duration::from_secs(60)));
    }

    #[test]
    fn mixed_burst_preserves_the_successful_prefix_on_error() {
        let (_, mut s) = migration::streams_pair();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = rx.local_addr().unwrap();
        let ps = packets(&[64, 1200, 1200, 1150, 80, 65535, 1100, 1100]);
        let (n, _) = transmit(&mut s, &tx, addr, &ps, Instant::now(), false);
        assert_eq!(n, 5);
        rx.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut buf = [0; 2048];
        for p in &ps[..n] {
            let size = rx.recv(&mut buf).unwrap();
            assert_eq!(&buf[..size], p.wire);
        }
        rx.set_nonblocking(true).unwrap();
        assert_eq!(
            rx.recv(&mut buf).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
