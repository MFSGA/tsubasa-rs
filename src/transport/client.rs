use super::*;

/// A multiplexed authenticated session. Clones and the streams opened
/// through them share one I/O task and one set of UDP sockets.
#[derive(Clone)]
pub struct Client {
    shared: Arc<Shared>,
}

impl Client {
    /// Connect on freshly bound UDP sockets.
    pub async fn connect(
        server: SocketAddr,
        key: Zeroizing<[u8; 32]>,
        config: ClientConfig,
    ) -> io::Result<Self> {
        validate(server, config)?;
        let bind = if server.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let sockets = (0..config.paths)
            .map(|_| UdpSocket::bind(bind))
            .collect::<io::Result<Vec<_>>>()?;
        Self::connect_on(server, key, config, sockets).await
    }
    /// Connect on dedicated application-supplied sockets. The application
    /// may set interface bindings, protection callbacks or marks first.
    pub async fn connect_on(
        server: SocketAddr,
        key: Zeroizing<[u8; 32]>,
        config: ClientConfig,
        sockets: Vec<UdpSocket>,
    ) -> io::Result<Self> {
        validate(server, config)?;
        if sockets.len() != config.paths {
            return Err(invalid("one UDP socket required per path"));
        }
        let (peer, sockets) =
            tokio::task::spawn_blocking(move || handshake(server, &key, config, sockets))
                .await
                .map_err(io::Error::other)?
                .map_err(protocol)?;
        let rx = sockets
            .iter()
            .map(Reader::new)
            .collect::<io::Result<Vec<_>>>()?;
        let signal = Arc::new(Notify::new());
        let mut driver = Driver::new(
            Arc::new(sockets.into_iter().next().unwrap()),
            server,
            peer,
            0,
            signal.clone(),
        );
        driver.beat = Some(Beat::new(config.keepalive, Instant::now()));
        let shared = driver.shared.clone();
        tokio::spawn(run(driver, rx, server, signal));
        Ok(Self { shared })
    }
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }
    pub fn open_tcp(&self, target: &str) -> io::Result<Stream> {
        self.shared.open(target, None, false).map(Stream)
    }
    pub fn open_background(&self, target: &str) -> io::Result<Stream> {
        self.shared.open(target, None, true).map(Stream)
    }
    pub fn open_udp(&self, target: &str) -> io::Result<Datagram> {
        let inbox = Inbox::default();
        let handle = self.shared.open(target, Some(inbox.clone()), false)?;
        Ok(Datagram::new(handle, inbox))
    }
    pub fn close(&self) {
        let mut wakes = Vec::new();
        self.shared.close(&mut self.shared.lock(), &mut wakes);
        self.shared.schedule();
        for waker in wakes {
            waker.wake();
        }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.shared.schedule();
    }
}
fn validate(server: SocketAddr, config: ClientConfig) -> io::Result<()> {
    config.link.validate()?;
    if server.port() == 0
        || server.ip().is_unspecified()
        || !(1..=16).contains(&config.paths)
        || config.keepalive > Duration::from_secs(86400)
    {
        return Err(invalid("invalid Tsubasa address, path count or keepalive"));
    }
    Ok(())
}
fn handshake(
    server: SocketAddr,
    key: &[u8; 32],
    config: ClientConfig,
    sockets: Vec<UdpSocket>,
) -> R<(StreamPeer<usize>, Vec<UdpSocket>)> {
    for sock in &sockets {
        sock.set_nonblocking(false)?;
        sock.connect(server)?;
        prepare_wire(sock)?;
    }
    let mut cache = HybridCache::default();
    let mut session = match config.link.datagrams {
        Datagrams::Disabled => cache.dial_streams(&sockets[0], key)?,
        mode => cache.dial_datagrams(&sockets[0], key, mode == Datagrams::Packet)?,
    };
    session.configure_profile(config.link.sizes, config.link.calibrate)?;
    for sock in &sockets {
        sock.set_read_timeout(None)?;
        sock.set_nonblocking(true)?;
    }
    for sock in sockets.iter().skip(1) {
        session.add_path(sock)?;
    }
    let token = OsRng.next_u32().max(1);
    Ok((StreamPeer::new(0, session, token)?, sockets))
}

async fn run(mut driver: Driver, sockets: Vec<Reader>, remote: SocketAddr, signal: Arc<Notify>) {
    let mut buf = vec![0; 65536];
    let mut start = 0;
    loop {
        if driver.drive(Instant::now(), None).is_err() {
            return;
        }
        if Arc::strong_count(&driver.shared) == 1 {
            // No application handles remain. Flush the final FIN or
            // RESET before retiring the session.
            return;
        }
        let deadline = driver.deadline();
        tokio::select! {
            result = readable(&sockets, start) => {
                let Ok(i) = result else { return };
                start = (i + 1) % sockets.len();
                let read = sockets[i].drain(&mut buf, Some(remote), BATCH, |bytes, _, now| {
                    driver.receive(bytes, remote, now);
                });
                if read.is_err() {
                    return;
                }
            }
            _ = signal.notified() => {}
            _ = tokio::time::sleep_until(deadline.into()) => {}
        }
    }
}

async fn readable(sockets: &[Reader], start: usize) -> io::Result<usize> {
    std::future::poll_fn(|cx| {
        for n in 0..sockets.len() {
            let i = (start + n) % sockets.len();
            if let Poll::Ready(result) = sockets[i].io.poll_recv_ready(cx) {
                return Poll::Ready(result.map(|_| i));
            }
        }
        Poll::Pending
    })
    .await
}
