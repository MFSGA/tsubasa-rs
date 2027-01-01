use super::*;

mod early;

const PENDING_BYTES: usize = 256 << 10;

// Several OPENs can arrive in a single frame. Bound handoffs across all
// peers, independently of the socket read budget and the queue capacity.
const ACCEPT_BURST: usize = 32;

/// A listener owns its UDP receive task. Dropping it aborts the task.
/// For synchronous socket release on owner shutdown use [Self::prepare].
pub struct Listener {
    local: SocketAddr,
    rx: mpsc::Receiver<Incoming>,
    task: tokio::task::JoinHandle<io::Result<()>>,
}
impl Listener {
    pub fn bind(addr: SocketAddr, users: Vec<User>, config: ServerConfig) -> io::Result<Self> {
        Self::from_socket(UdpSocket::bind(addr)?, users, config)
    }
    pub fn from_socket(
        socket: UdpSocket,
        users: Vec<User>,
        config: ServerConfig,
    ) -> io::Result<Self> {
        let runtime = tokio::runtime::Handle::try_current().map_err(io::Error::other)?;
        let local = socket.local_addr()?;
        let (rx, driver) = Self::prepare(socket, users, config)?;
        let task = runtime.spawn(driver);
        Ok(Self { local, rx, task })
    }

    /// Prepare a listener without spawning. Poll the returned driver for
    /// the entire lifetime of the service alongside the incoming queue.
    /// If both share a task, drain queued flows before polling the driver
    /// again. A full queue rejects additional flows without waiting.
    /// Dropping the driver releases both socket handles and wakes flows.
    /// The driver stops when the receiver closes.
    pub fn prepare(
        socket: UdpSocket,
        users: Vec<User>,
        config: ServerConfig,
    ) -> io::Result<(
        mpsc::Receiver<Incoming>,
        impl Future<Output = io::Result<()>> + Send + 'static,
    )> {
        config.link.validate()?;
        if config.idle.is_zero()
            || config.idle > Duration::from_secs(86400 * 7)
            || !(1..=4096).contains(&config.max_sessions)
        {
            return Err(invalid("invalid session idle time or limit"));
        }
        if users.is_empty() || users.len() > 256 {
            return Err(invalid("expected 1 to 256 users"));
        }
        for (i, user) in users.iter().enumerate() {
            if users[..i]
                .iter()
                .any(|other| other.name == user.name || other.key == user.key)
            {
                return Err(invalid("duplicate Tsubasa user or key"));
            }
        }
        tokio::runtime::Handle::try_current().map_err(io::Error::other)?;
        prepare_wire(&socket).map_err(protocol)?;
        let rx_socket = Reader::new(&socket)?;
        let (tx, rx) = mpsc::channel(256);
        let endpoint = Endpoint {
            socket: Arc::new(socket),
            config,
            tx,
            users: users
                .into_iter()
                .map(|u| {
                    let hs = match config.link.datagrams {
                        Datagrams::Disabled => HybridResponder::with_streams(),
                        mode => HybridResponder::with_stream_datagrams(mode == Datagrams::Packet),
                    };
                    Account {
                        name: u.name.into(),
                        key: u.key,
                        hs,
                    }
                })
                .collect(),
            claims: HashMap::new(),
            pending: HashMap::new(),
            peers: HashMap::new(),
            retired: HashMap::new(),
            signal: Arc::new(Notify::new()),
        };
        Ok((rx, endpoint.run(rx_socket)))
    }
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }
    pub async fn accept(&mut self) -> io::Result<Incoming> {
        self.rx.recv().await.ok_or_else(closed)
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}
struct Account {
    name: Arc<str>,
    key: Zeroizing<[u8; 32]>,
    hs: HybridResponder,
}
struct Claim {
    user: usize,
    at: Instant,
    complete: bool,
}
struct Pending {
    user: usize,
    session: Session,
    began: Instant,
    early: early::Datagrams,
}
struct Endpoint {
    socket: Arc<UdpSocket>,
    config: ServerConfig,
    users: Vec<Account>,
    tx: mpsc::Sender<Incoming>,
    claims: HashMap<[u8; 32], Claim>,
    pending: HashMap<u32, Pending>,
    peers: HashMap<u32, Driver>,
    retired: HashMap<u32, (u32, Instant)>,
    signal: Arc<Notify>,
}

impl Endpoint {
    /// Authenticate before allocating session state. Fragment ownership
    /// is bound to the first authenticated user and kept across retries.
    fn handshake(&mut self, b: &[u8], from: SocketAddr, now: Instant) -> R<()> {
        if !(128..=600).contains(&b.len()) {
            return Ok(());
        }
        let key: [u8; 32] = b[4..36].try_into()?;
        let claim = self.claims.get(&key);
        if claim.is_none()
            && (self.claims.len() >= 4096
                || self.pending.len() + self.peers.len() >= self.config.max_sessions)
        {
            return Ok(());
        }
        let users = match claim {
            Some(c) => c.user..c.user + 1,
            None => 0..self.users.len(),
        };
        for i in users {
            let user = &mut self.users[i];
            let Ok((replies, session)) =
                user.hs
                    .receive(from.ip(), b, &user.key, claim.is_some_and(|c| c.complete))
            else {
                continue;
            };
            let entry = self.claims.entry(key).or_insert(Claim {
                user: i,
                at: now,
                complete: false,
            });
            if let Some(mut session) = session {
                entry.complete = true;
                entry.at = now;
                let sid = session.id();
                if !session.streams_available()
                    || self.pending.len() + self.peers.len() >= self.config.max_sessions
                    || self.retired.contains_key(&sid)
                    || self.peers.contains_key(&sid)
                    || self.pending.contains_key(&sid)
                {
                    return Ok(());
                }
                let link = self.config.link;
                session.configure_profile(link.sizes, link.calibrate)?;
                session.set_stream_queue_limit(PENDING_BYTES)?;
                self.pending.insert(
                    sid,
                    Pending {
                        session,
                        user: i,
                        began: now,
                        early: early::Datagrams::default(),
                    },
                );
            }
            for reply in replies {
                self.socket.send_to(&reply, from)?;
            }
            return Ok(());
        }
        Ok(())
    }

    fn packet(&mut self, b: &mut [u8], from: SocketAddr, now: Instant) -> R<()> {
        let Some(header) = b.get(..4) else {
            return Ok(());
        };
        let sid = u32::from_be_bytes(header.try_into()?);
        if sid == 0 {
            return self.handshake(b, from, now);
        }
        if let Some(peer) = self.peers.get_mut(&sid) {
            peer.receive_listener(b, from, now);
            return Ok(());
        }
        let Some(wait) = self.pending.get_mut(&sid) else {
            // During the short replacement grace period an old socket
            // may still deliver authenticated frames.
            if let Some(&(active, until)) = self.retired.get(&sid)
                && now < until
                && let Some(owner) = self.peers.get_mut(&active)
            {
                owner.receive_listener(b, from, now);
            }
            return Ok(());
        };
        for (_, data) in wait
            .session
            .receive_packet(crate::auth::Input::Socket(b), Some(from))?
        {
            if wait.session.separate_datagrams() {
                wait.early.push(data);
            }
        }
        wait.session.answer(&self.socket, from)?;
        if let Some(old) = wait.session.replaces() {
            let candidate = self.pending.remove(&sid).unwrap();
            let Some(previous) = self
                .peers
                .get_mut(&old)
                .filter(|p| p.user == candidate.user)
            else {
                return Ok(());
            };
            // Complete earlier arrivals on the old link before replacing it.
            previous.finish_input();
            let dispatch = {
                let mut state = previous.shared.lock();
                state
                    .link
                    .replace(&candidate.user, candidate.session, now)?;
                state.remote = from;
                state.seq = 0;
                candidate.early.dispatch(state.link.connection());
                state.link.dispatch(now)
            };
            let mut previous = self.peers.remove(&old).unwrap();
            for (dest, _) in self.retired.values_mut() {
                if *dest == old {
                    *dest = sid;
                }
            }
            self.retired
                .insert(old, (sid, now + Duration::from_secs(2)));
            previous.activate(now);
            self.peers.insert(sid, previous);
            dispatch?;
        } else if let Some(token) = wait.session.pending_stream_token() {
            let candidate = self.pending.remove(&sid).unwrap();
            let mut link = StreamPeer::new(candidate.user, candidate.session, token)?;
            candidate.early.dispatch(link.connection());
            link.dispatch(now)?;
            let peer = Driver::new(
                self.socket.clone(),
                from,
                link,
                candidate.user,
                self.signal.clone(),
            );
            self.peers.insert(sid, peer);
        }
        Ok(())
    }

    async fn run(mut self, rx: Reader) -> io::Result<()> {
        let mut rx = receive::ListenerReader::new(rx);
        let mut reclaim = Instant::now();
        // Small groups of OPENs can span many consecutive socket reads.
        let mut remaining = ACCEPT_BURST;
        loop {
            let now = Instant::now();
            if now >= reclaim {
                self.retired.retain(|_, (_, until)| now < *until);
                self.claims.retain(|_, c| {
                    now.duration_since(c.at)
                        < Duration::from_secs(if c.complete { 241 } else { 30 })
                });
                self.pending
                    .retain(|_, s| now.duration_since(s.began) < Duration::from_secs(30));
                reclaim = now + Duration::from_secs(1);
            }
            let mut due = reclaim;
            let mut ready = 0;
            self.peers.retain(|_, peer| {
                if remaining == 0 {
                    return true;
                }
                if now >= peer.heard + self.config.idle {
                    peer.finish_input();
                    if now >= peer.heard + self.config.idle {
                        return false;
                    }
                }
                let batch = peer::Admission {
                    tx: &self.tx,
                    user: &self.users[peer.user].name,
                    remaining: &mut remaining,
                };
                let Ok(woken) = peer.drive(now, Some(batch)) else {
                    return false;
                };
                ready += woken;
                due = due.min(peer.deadline()).min(peer.heard + self.config.idle);
                true
            });
            if remaining == 0 {
                // Give the consumer a turn, then service deferred events
                // before reading more packets. Never await queue space.
                remaining = ACCEPT_BURST;
                tokio::task::yield_now().await;
                if self.tx.is_closed() {
                    return Ok(());
                }
                continue;
            }
            // A socket can remain readable for many consecutive turns.
            // Give a group of ready UDP readers a chance to make progress.
            if ready >= 8 {
                tokio::task::yield_now().await;
            }
            tokio::select! {
                ready = rx.readable() => {
                    ready?;
                    rx.drain(|bytes, from, at| {
                        // Invalid packets cannot tear down the listening socket.
                        let _ = self.packet(bytes, from, at);
                    })?;
                }
                _ = self.tx.closed() => return Ok(()),
                _ = self.signal.notified() => {}
                _ = tokio::time::sleep_until(due.into()) => {}
            }
        }
    }
}
