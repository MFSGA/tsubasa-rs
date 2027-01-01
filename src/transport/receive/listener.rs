//! A Linux listener can read several independent UDP groups in one syscall.
//! Each slot retains its own peer and GRO metadata. Never reuse a slot until
//! every group from the previous syscall has been consumed.
use super::*;

const CAPACITY: usize = 65536;
#[cfg(target_os = "linux")]
const SLOTS: usize = 8;

pub(in crate::transport) struct ListenerReader {
    socket: Reader,
    bytes: Vec<u8>,
    #[cfg(target_os = "linux")]
    multi: Option<Multi>,
}

impl ListenerReader {
    pub fn new(socket: Reader) -> Self {
        #[cfg(target_os = "linux")]
        let count = if socket.gro { SLOTS } else { 1 };
        #[cfg(not(target_os = "linux"))]
        let count = 1;
        Self {
            #[cfg(target_os = "linux")]
            multi: socket.gro.then(Multi::new),
            socket,
            bytes: vec![0; CAPACITY * count],
        }
    }

    pub async fn readable(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        if self.multi.as_ref().is_some_and(|m| !m.pending.is_empty()) {
            tokio::task::consume_budget().await;
            return Ok(());
        }
        self.socket.io.readable().await
    }

    pub fn drain(&mut self, packet: impl FnMut(&mut [u8], SocketAddr, Instant)) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        let (mut packet, mut left) = (packet, BATCH);
        #[cfg(not(target_os = "linux"))]
        let left = BATCH;
        #[cfg(target_os = "linux")]
        if let Some(multi) = &mut self.multi {
            match multi.drain(&self.socket.io, &mut self.bytes, &mut left, &mut packet) {
                Err(err) if unsupported(&err) => {
                    // No group was consumed by the rejected syscall. Retire
                    // the extra slots and retry with recvmsg immediately.
                    self.multi = None;
                    self.bytes.truncate(CAPACITY);
                    self.bytes.shrink_to_fit();
                }
                result => return result,
            }
        }
        self.socket
            .drain(&mut self.bytes[..CAPACITY], None, left, packet)
    }
}

#[cfg(target_os = "linux")]
fn unsupported(error: &io::Error) -> bool {
    use nix::errno::Errno;
    error.raw_os_error().is_some_and(|code| {
        matches!(
            Errno::from_raw(code),
            Errno::ENOSYS | Errno::EOPNOTSUPP | Errno::EPERM | Errno::EINVAL
        )
    })
}

#[cfg(target_os = "linux")]
struct Multi {
    pending: VecDeque<(usize, Option<Group>)>,
}

#[cfg(target_os = "linux")]
impl Multi {
    fn new() -> Self {
        Self {
            pending: VecDeque::with_capacity(SLOTS),
        }
    }

    fn drain(
        &mut self,
        socket: &AsyncSocket,
        buf: &mut [u8],
        left: &mut usize,
        mut packet: impl FnMut(&mut [u8], SocketAddr, Instant),
    ) -> io::Result<()> {
        while *left > 0 {
            if self.pending.is_empty() {
                let read = socket.try_io(tokio::io::Interest::READABLE, || {
                    self.fill(socket, buf, (*left).min(SLOTS))
                });
                match read {
                    Ok(()) if self.pending.is_empty() => break,
                    Ok(()) => (),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
                        *left -= 1;
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            // Finish one GRO group even if it crosses the turn budget.
            // Later slots remain readable without another kernel event.
            let (slot, meta) = self.pending.pop_front().unwrap();
            let Some((size, peer, stride)) = meta else {
                *left -= 1;
                continue;
            };
            let start = slot * CAPACITY;
            let parts = buf[start..start + size].chunks_mut(stride);
            *left = left.saturating_sub(parts.len().max(1));
            let now = Instant::now();
            for bytes in parts {
                packet(bytes, peer, now);
            }
        }
        Ok(())
    }

    fn fill(&mut self, socket: &AsyncSocket, buf: &mut [u8], count: usize) -> io::Result<()> {
        use nix::sys::socket::{MsgFlags, MultiHeaders, SockaddrStorage, recvmmsg};
        use std::{io::IoSliceMut, os::fd::AsRawFd};

        let (slots, _) = buf.as_chunks_mut::<CAPACITY>();
        let mut slices = slots
            .first_chunk_mut::<SLOTS>()
            .unwrap()
            .each_mut()
            .map(|s| [IoSliceMut::new(s)]);
        // recvmmsg overwrites msg_controllen and msg_namelen. Fresh headers
        // ensure a plain datagram cannot truncate the next GRO control data.
        let mut headers = MultiHeaders::<SockaddrStorage>::preallocate(
            count,
            Some(Vec::with_capacity(CONTROL_BYTES)),
        );
        let messages = recvmmsg(
            socket.as_raw_fd(),
            &mut headers,
            &mut slices[..count],
            MsgFlags::MSG_DONTWAIT,
            None,
        )?;
        for (slot, message) in messages.enumerate() {
            // A malformed slot must not suppress the rest of this syscall.
            self.pending.push_back((slot, describe(message).ok()));
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use nix::sys::socket::{ControlMessage, MsgFlags, SockaddrStorage, sendmsg};
    use std::{io::IoSlice, os::fd::AsRawFd};

    #[tokio::test]
    async fn plain_and_segmented_datagrams_from_multiple_peers_keep_their_metadata() {
        let a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (from_a, from_b) = (a.local_addr().unwrap(), b.local_addr().unwrap());
        for fallback in [false, true] {
            let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            let dst = sock.local_addr().unwrap();
            let mut rx = ListenerReader::new(Reader::new(&sock).unwrap());
            if fallback {
                rx.multi = None;
            }
            for round in 0..2 {
                let mut expected = vec![];
                // A full syscall of plain messages must not shorten the
                // control space for a later segmented write at the same slot.
                if round == 0 {
                    for i in 0..SLOTS as u8 {
                        a.send_to(&[i], dst).unwrap();
                        expected.push((from_a, vec![i]));
                    }
                } else {
                    let payload: Vec<_> = (0..3700).map(|n| (n % 251) as u8).collect();
                    if sendmsg(
                        b.as_raw_fd(),
                        &[IoSlice::new(&payload)],
                        &[ControlMessage::UdpGsoSegments(&1200)],
                        MsgFlags::empty(),
                        Some(&SockaddrStorage::from(dst)),
                    )
                    .is_err()
                    {
                        for part in payload.chunks(1200) {
                            b.send_to(part, dst).unwrap();
                        }
                    }
                    expected.extend(payload.chunks(1200).map(|p| (from_b, p.to_vec())));
                    a.send_to(&[], dst).unwrap();
                    a.send_to(b"after", dst).unwrap();
                    expected.push((from_a, b"after".to_vec()));
                }
                let mut got = Vec::new();
                tokio::time::timeout(Duration::from_secs(2), async {
                    while got.len() < expected.len() {
                        rx.readable().await.unwrap();
                        rx.drain(|p, peer, _| got.push((peer, p.to_vec()))).unwrap();
                    }
                })
                .await
                .unwrap();
                assert_eq!(got, expected);
            }
        }
    }

    #[tokio::test]
    async fn listener_shares_one_turn_budget_across_receive_calls() {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut rx = ListenerReader::new(Reader::new(&sock).unwrap());
        let dst = sock.local_addr().unwrap();
        for n in 0..BATCH + SLOTS {
            tx.send_to(&[n as u8], dst).unwrap();
        }
        let mut got = Vec::new();
        // Also exercised with recvmmsg unavailable after the first group.
        for end in [BATCH, BATCH + SLOTS] {
            tokio::time::timeout(Duration::from_secs(2), rx.readable())
                .await
                .unwrap()
                .unwrap();
            rx.drain(|data, _, _| got.extend_from_slice(data)).unwrap();
            assert_eq!(got, (0..end as u8).collect::<Vec<_>>());
        }
    }

    #[tokio::test]
    async fn additional_socket_metadata_does_not_truncate_the_control_buffer() {
        use nix::sys::socket::{setsockopt, sockopt};
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        // Supplied sockets may already include unrelated ancillary data.
        setsockopt(&sock, sockopt::ReceiveTimestampns, &true).unwrap();
        setsockopt(&sock, sockopt::Ipv4PacketInfo, &true).unwrap();
        setsockopt(&sock, sockopt::Ipv4RecvTtl, &true).unwrap();
        let mut rx = ListenerReader::new(Reader::new(&sock).unwrap());
        let expected = tx.local_addr().unwrap();
        for payload in [b"a", b"b"] {
            tx.send_to(payload, sock.local_addr().unwrap()).unwrap();
        }
        let mut got = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), rx.readable())
            .await
            .unwrap()
            .unwrap();
        rx.drain(|data, from, _| {
            assert_eq!(from, expected);
            got.push(data.to_vec());
        })
        .unwrap();
        assert_eq!(got, [b"a", b"b"]);
    }

    #[tokio::test]
    async fn a_full_turn_defers_other_slots_without_waiting_for_more_network_input() {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = sock.local_addr().unwrap();
        let mut rx = ListenerReader::new(Reader::new(&sock).unwrap());
        let mut multi = Multi::new();
        // Synthesize the kernel's two different GRO records. The first
        // crosses the soft budget and must be completed in order.
        multi.pending.push_back((0, Some((BATCH + 2, peer, 1))));
        multi.pending.push_back((1, None));
        multi.pending.push_back((2, Some((6, peer, 4))));
        rx.multi = Some(multi);
        rx.bytes.resize(SLOTS * CAPACITY, 0);
        rx.bytes[2 * CAPACITY..2 * CAPACITY + 6].copy_from_slice(b"abcdef");
        let mut got = Vec::new();
        rx.drain(|p, _, _| got.push(p.to_vec())).unwrap();
        assert_eq!(got, vec![vec![0]; BATCH + 2]);
        got.clear();
        tokio::time::timeout(Duration::from_secs(1), rx.readable())
            .await
            .unwrap()
            .unwrap();
        rx.drain(|p, _, _| got.push(p.to_vec())).unwrap();
        assert_eq!(got, [b"abcd".to_vec(), b"ef".to_vec()]);
        assert!(rx.multi.as_ref().unwrap().pending.is_empty());
    }

    #[test]
    fn unsupported_multi_receive_is_distinct_from_fatal_socket_errors() {
        use nix::errno::Errno;
        for code in [
            Errno::ENOSYS,
            Errno::EOPNOTSUPP,
            Errno::EINVAL,
            Errno::EPERM,
        ] {
            assert!(unsupported(&code.into()));
        }
        for code in [Errno::EBADF, Errno::EAGAIN, Errno::ECONNREFUSED] {
            assert!(!unsupported(&code.into()));
        }
    }
}
