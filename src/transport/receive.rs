//! A read may contain several datagrams on Linux. Only the kernel's
//! control message supplies the split points. Authenticate each separately.
use super::*;

mod listener;
pub(super) use listener::ListenerReader;

pub(super) struct Reader {
    pub io: AsyncSocket,
    #[cfg(target_os = "linux")]
    gro: bool,
}

impl Reader {
    pub fn new(socket: &UdpSocket) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        let io = AsyncSocket::from_std(socket.try_clone()?)?;
        #[cfg(target_os = "linux")]
        let gro =
            nix::sys::socket::setsockopt(socket, nix::sys::socket::sockopt::UdpGroSegment, &true)
                .is_ok();
        Ok(Self {
            io,
            #[cfg(target_os = "linux")]
            gro,
        })
    }

    fn receive(
        &self,
        buf: &mut [u8],
        peer: Option<SocketAddr>,
    ) -> io::Result<(usize, SocketAddr, usize)> {
        #[cfg(target_os = "linux")]
        if self.gro {
            return self.io.try_io(tokio::io::Interest::READABLE, || {
                receive_group(&self.io, buf)
            });
        }
        let (n, from) = match peer {
            Some(from) => (self.io.try_recv(buf)?, from),
            None => self.io.try_recv_from(buf)?,
        };
        Ok((n, from, n.max(1)))
    }

    pub fn drain(
        &self,
        buf: &mut [u8],
        peer: Option<SocketAddr>,
        mut left: usize,
        mut packet: impl FnMut(&mut [u8], SocketAddr, Instant),
    ) -> io::Result<()> {
        while left > 0 {
            let (n, from, stride) = match self.receive(buf, peer) {
                Ok(group) => group,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if peer.is_none() && e.kind() == ErrorKind::ConnectionRefused => {
                    left -= 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            // Finish a group already returned by the kernel. Charge the
            // budget in wire packets so a busy socket cannot monopolize I/O.
            let now = Instant::now();
            let parts = buf[..n].chunks_mut(stride);
            left = left.saturating_sub(parts.len().max(1));
            for bytes in parts {
                packet(bytes, from, now);
            }
        }
        Ok(())
    }
}

// A caller-provided socket can report timestamps, destination, TTL and
// GRO metadata together. Use the same control space for both read paths.
#[cfg(target_os = "linux")]
const CONTROL_BYTES: usize = 128;

#[cfg(target_os = "linux")]
fn receive_group(rx: &AsyncSocket, buf: &mut [u8]) -> io::Result<(usize, SocketAddr, usize)> {
    use nix::sys::socket::{MsgFlags, SockaddrStorage, recvmsg};
    use std::{io::IoSliceMut, os::fd::AsRawFd};
    let mut control = [0u8; CONTROL_BYTES];
    let mut iov = [IoSliceMut::new(buf)];
    let msg = recvmsg::<SockaddrStorage>(
        rx.as_raw_fd(),
        &mut iov,
        Some(&mut control),
        MsgFlags::empty(),
    )?;
    describe(msg)
}

#[cfg(target_os = "linux")]
type Group = (usize, SocketAddr, usize);

#[cfg(target_os = "linux")]
fn describe(
    msg: nix::sys::socket::RecvMsg<'_, '_, nix::sys::socket::SockaddrStorage>,
) -> io::Result<Group> {
    use nix::sys::socket::{ControlMessageOwned, MsgFlags};
    let addr = msg
        .address
        .and_then(|a| {
            a.as_sockaddr_in()
                .copied()
                .map(SocketAddr::from)
                .or_else(|| a.as_sockaddr_in6().copied().map(SocketAddr::from))
        })
        .ok_or_else(|| invalid("missing UDP peer address"))?;
    if msg
        .flags
        .intersects(MsgFlags::MSG_TRUNC | MsgFlags::MSG_CTRUNC)
    {
        return Ok((0, addr, 1));
    }
    let mut stride = msg.bytes.max(1);
    for cmsg in msg.cmsgs()? {
        if let ControlMessageOwned::UdpGroSegments(size) = cmsg
            && size > 0
        {
            stride = size as usize;
        }
    }
    Ok((msg.bytes, addr, stride))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use nix::sys::socket::{ControlMessage, MsgFlags, SockaddrStorage, sendmsg};
    use std::{io::IoSlice, os::fd::AsRawFd};

    #[tokio::test]
    async fn grouped_and_ordinary_receives_keep_boundaries_and_sender() {
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let src = tx.local_addr().unwrap();
        for enabled in [false, true] {
            let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            let dst = sock.local_addr().unwrap();
            let mut rx = Reader::new(&sock).unwrap();
            if !enabled && rx.gro {
                nix::sys::socket::setsockopt(
                    &sock,
                    nix::sys::socket::sockopt::UdpGroSegment,
                    &false,
                )
                .unwrap();
                rx.gro = false;
            }
            let bytes: Vec<_> = (0..39617).map(|n| n as u8).collect();
            if sendmsg(
                tx.as_raw_fd(),
                &[IoSlice::new(&bytes)],
                &[ControlMessage::UdpGsoSegments(&1200)],
                MsgFlags::empty(),
                Some(&SockaddrStorage::from(dst)),
            )
            .is_err()
            {
                for part in bytes.chunks(1200) {
                    tx.send_to(part, dst).unwrap();
                }
            }
            tx.send_to(b"next", dst).unwrap();
            let mut found = vec![];
            let mut buf = vec![0; 65536];
            let want: Vec<_> = bytes.chunks(1200).chain([b"next".as_slice()]).collect();
            tokio::time::timeout(Duration::from_secs(2), async {
                while found.len() < want.len() {
                    rx.io.readable().await.unwrap();
                    rx.drain(&mut buf, None, BATCH, |part, from, _| {
                        assert_eq!(from, src);
                        found.push(part.to_vec());
                    })
                    .unwrap();
                }
            })
            .await
            .unwrap();
            assert_eq!(found, want);
        }
    }
}
