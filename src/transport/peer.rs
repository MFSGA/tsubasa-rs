use super::*;
use handle::Handle;

mod input;

// All peers on a listener share the same budget for this turn. A client
// driver has no accept queue and must reject unsolicited OPENs as before.
pub(super) struct Admission<'a> {
    pub tx: &'a mpsc::Sender<Incoming>,
    pub user: &'a Arc<str>,
    pub remaining: &'a mut usize,
}

#[derive(Default)]
pub(super) struct Channel {
    pub incoming: VecDeque<Vec<u8>>,
    pub start: usize,
    pub reader: Option<Waker>,
    pub writer: Option<Waker>,
    pub udp: Option<Inbox>,
    pub eof: bool,
    pub fin: bool,
    pub error: bool,
    pub abandoned: Option<Instant>,
}
impl Channel {
    pub fn unread(&self) -> usize {
        self.incoming.iter().map(Vec::len).sum::<usize>() - self.start
    }
    pub fn finish_reader(&mut self) -> Option<Waker> {
        match &self.udp {
            Some(inbox) => inbox.finish(self.error),
            None => self.reader.take(),
        }
    }
    fn wake(&mut self, wakes: &mut Vec<Waker>) {
        wakes.extend(self.finish_reader());
        wakes.extend(self.writer.take());
    }
}

pub(super) struct State {
    pub link: StreamPeer<usize>,
    pub flows: HashMap<u64, Channel>,
    pub remote: SocketAddr,
    pub seq: u32,
    pub writers_waiting: bool,
    // Updated under the same lock as the send. The driver also wakes on
    // input and explicit application work independently of this deadline.
    armed: Option<Instant>,
}
impl State {
    pub fn reset(&mut self, id: u64) {
        if let Some(c) = self.flows.get_mut(&id) {
            c.error = true;
            let _ = self.link.connection().reset(id, 1);
        }
    }
}
pub(super) struct Shared {
    pub replies: handle::coalesce::Replies,
    state: Mutex<State>,
    pub socket: std::sync::Weak<UdpSocket>,
    pub closed: AtomicBool,
    dirty: AtomicBool,
    notify: Arc<Notify>,
}
impl Shared {
    pub fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
    pub fn close(&self, state: &mut State, wakes: &mut Vec<Waker>) {
        // Close every inbox at one point before walking the flows. Readers
        // share this flag even when a different inbox lock delays cleanup.
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        for channel in state.flows.values_mut() {
            channel.error = true;
            channel.wake(wakes);
        }
    }
    pub fn schedule(&self) {
        if !self.dirty.swap(true, Ordering::AcqRel) {
            self.notify.notify_one();
        }
    }
    // Packet-mode writes have already reached the socket. A turn of the
    // stream scheduler is needed only for new work or an earlier timer.
    pub fn after_packet(&self, state: &State) {
        if state.writers_waiting || state.link.session().packet_needs_drive(state.armed) {
            self.schedule();
        }
    }
    pub fn open(
        self: &Arc<Self>,
        target: &str,
        udp: Option<Inbox>,
        last: bool,
    ) -> io::Result<Handle> {
        if !valid_target(target) {
            return Err(invalid("expected a host and port"));
        }
        let mut state = self.lock();
        if self.closed.load(Ordering::Acquire) {
            return Err(closed());
        }
        if udp.is_some() && !state.link.session().stream_datagrams() {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "peer did not negotiate Tsubasa UDP",
            ));
        }
        let c = state.link.connection();
        let id = if udp.is_some() {
            c.open_udp(target)
        } else if last {
            c.open_last(target)
        } else {
            c.open(target)
        }
        .map_err(protocol)?;
        state.flows.insert(
            id,
            Channel {
                udp,
                ..Default::default()
            },
        );
        self.schedule();
        Ok(Handle {
            peer: self.clone(),
            id,
        })
    }
}

pub(super) struct Driver {
    pub shared: Arc<Shared>,
    socket: Arc<UdpSocket>,
    pub user: usize,
    pub heard: Instant,
    pub beat: Option<Beat>,
    next: Option<Instant>,
    reap: Instant,
    wakes: Vec<Waker>,
    pending: input::Pending,
}

impl Driver {
    pub fn new(
        socket: Arc<UdpSocket>,
        remote: SocketAddr,
        link: StreamPeer<usize>,
        user: usize,
        notify: Arc<Notify>,
    ) -> Self {
        let now = Instant::now();
        let shared = Arc::new(Shared {
            replies: handle::coalesce::Replies::default(),
            socket: Arc::downgrade(&socket),
            notify,
            closed: AtomicBool::new(false),
            dirty: AtomicBool::new(true),
            state: Mutex::new(State {
                link,
                flows: HashMap::new(),
                remote,
                seq: 0,
                writers_waiting: false,
                armed: None,
            }),
        });
        Self {
            shared,
            socket,
            user,
            heard: now,
            beat: None,
            next: Some(now),
            reap: now + Duration::from_secs(5),
            wakes: Vec::new(),
            pending: input::Pending::default(),
        }
    }
    pub fn deadline(&self) -> Instant {
        self.next
            .into_iter()
            .chain(self.beat.as_ref().and_then(Beat::deadline))
            .fold(self.reap, Instant::min)
    }
    pub fn receive(&mut self, data: &mut [u8], source: SocketAddr, now: Instant) {
        let mut state = self.shared.lock();
        if state
            .link
            .receive_packet(crate::auth::Input::Socket(data), source, now)
            .is_ok()
        {
            self.heard = now;
            if let Some(beat) = &mut self.beat {
                beat.heard(now);
            }
            self.next = Some(now);
        }
    }
    pub fn activate(&mut self, now: Instant) {
        self.heard = now;
        self.next = Some(now);
    }
    /// Service timers and app notifications without scanning idle streams
    /// when an unrelated peer is active on the same socket.
    pub fn drive(&mut self, now: Instant, mut accept: Option<Admission<'_>>) -> R<usize> {
        let due = now >= self.deadline();
        if !due && self.pending.is_empty() && !self.shared.dirty.load(Ordering::Acquire) {
            return Ok(0);
        }
        let notified = self.shared.dirty.swap(false, Ordering::AcqRel);
        let mut state = self.shared.lock();
        if let Some(at) = self.pending.apply(&mut state.link) {
            self.heard = at;
        } else if !due && !notified {
            // The pending inputs were all rejected. Leave the old timer armed.
            return Ok(0);
        }
        if self.shared.closed.load(Ordering::Acquire) || state.link.session().closed() {
            return Err("closed stream session".into());
        }
        if let Some(beat) = &mut self.beat {
            beat.tick(state.link.session_mut(), &self.socket)?;
        }
        let ready = events(&self.shared, &mut state, accept.as_mut(), &mut self.wakes)?;
        if accept.is_some() {
            self.shared.replies.observe(&state);
        }
        if now >= self.reap {
            self.reap = now + Duration::from_secs(5);
            let State { flows, link, .. } = &mut *state;
            flows.retain(|&id, c| {
                if c.abandoned
                    .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(10))
                {
                    let _ = link.connection().reset(id, 1);
                    let _ = link.connection().release(id);
                    false
                } else {
                    true
                }
            });
        }
        let remote = state.remote;
        let count = state.link.flush(&self.socket, remote)?;
        // An OPEN can be followed by data already in the event queue.
        // Resume even if the socket goes quiet and nobody wakes the peer.
        self.next =
            if count >= crate::session::STREAM_BURST || accept.is_some_and(|a| *a.remaining == 0) {
                Some(now)
            } else {
                state.link.next_send()
            };
        state.armed = self.next;
        if std::mem::take(&mut state.writers_waiting) {
            for ch in state.flows.values_mut() {
                self.wakes.extend(ch.writer.take());
            }
        }
        drop(state);
        for w in self.wakes.drain(..) {
            w.wake();
        }
        Ok(ready)
    }
}
impl Drop for Driver {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        self.shared.close(&mut state, &mut self.wakes);
        // Best effort on shutdown. A lost GONE is covered by the
        // server's idle deadline or the client's keepalive checks.
        let token = state.link.connection().token();
        let remote = state.remote;
        let gone = state.link.connection().close();
        let _ = state
            .link
            .session_mut()
            .send_stream_packet(&self.socket, remote, token, &gone);
        drop(state);
        for w in self.wakes.drain(..) {
            w.wake();
        }
    }
}

// Reject reserved prefixes, invalid IPv6 brackets and missing ports
// before the application routes the target. The host still owns policy.
fn valid_target(target: &str) -> bool {
    let Some((host, port)) = target.rsplit_once(':') else {
        return false;
    };
    if host.is_empty()
        || !port.bytes().all(|b| b.is_ascii_digit())
        || !port.parse::<u16>().is_ok_and(|p| p != 0)
    {
        return false;
    }
    if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        ip.parse::<std::net::Ipv6Addr>().is_ok()
    } else {
        !host.contains([':', '/', '[', ']', '@', '\\'])
            && !host.chars().any(|c| c.is_whitespace() || c.is_control())
    }
}

fn events(
    shared: &Arc<Shared>,
    state: &mut State,
    mut accept: Option<&mut Admission<'_>>,
    wakes: &mut Vec<Waker>,
) -> R<usize> {
    let mut ready = 0;
    let State {
        link,
        flows,
        remote,
        ..
    } = state;
    let udp_ok = link.session().stream_datagrams();
    let conn = link.connection();
    while let Some(event) = conn.take_event() {
        match event {
            Event::Opened { id, target } => {
                let udp = target.starts_with("udp:");
                let target = target.strip_prefix("udp:").unwrap_or(&target);
                let Some((permit, batch)) = accept
                    .as_deref_mut()
                    .filter(|_| valid_target(target) && (!udp || udp_ok))
                    .and_then(|batch| Some((batch.tx.try_reserve().ok()?, batch)))
                else {
                    conn.reset(id, 1)?;
                    if conn.release(id).is_err() {
                        flows.insert(
                            id,
                            Channel {
                                error: true,
                                abandoned: Some(Instant::now()),
                                ..Default::default()
                            },
                        );
                    }
                    continue;
                };
                let inbox = udp.then(Inbox::default);
                flows.insert(
                    id,
                    Channel {
                        udp: inbox.clone(),
                        ..Default::default()
                    },
                );
                let h = Handle {
                    peer: shared.clone(),
                    id,
                };
                let flow = if let Some(inbox) = inbox {
                    Flow::Udp(Datagram::new(h, inbox))
                } else {
                    Flow::Tcp(Stream(h))
                };
                permit.send(Incoming {
                    user: batch.user.clone(),
                    source: *remote,
                    target: target.to_owned(),
                    flow,
                });
                *batch.remaining -= 1;
                if *batch.remaining == 0 {
                    break;
                }
            }
            Event::Data { id, bytes } => {
                let Some(ch) = flows.get_mut(&id) else {
                    // The application can reject a handoff between turns.
                    // Drop could not release the slot with events pending.
                    conn.consumed_by_app(id, bytes.len());
                    let _ = conn.release(id);
                    continue;
                };
                if ch.abandoned.is_some() || ch.error || ch.udp.is_some() {
                    conn.consumed_by_app(id, bytes.len());
                    continue;
                }
                // Coalesce tiny fragments to bound queue metadata. Large
                // blocks move into the read queue without another copy.
                if let Some(last) = ch.incoming.back_mut()
                    && last.len() < 1024
                    && bytes.len() < 1024
                {
                    last.extend_from_slice(&bytes);
                } else {
                    ch.incoming.push_back(bytes);
                }
                wakes.extend(ch.reader.take());
            }
            Event::Datagram { id, bytes } => {
                let Some(ch) = flows.get(&id) else {
                    // As for Data, retry after removing the queued event.
                    let _ = conn.release(id);
                    continue;
                };
                if let Some(inbox) = &ch.udp
                    && let Some(reader) = inbox.push(bytes)
                {
                    ready += 1;
                    wakes.push(reader);
                }
            }
            Event::Finished { id } | Event::Reset { id, .. } => {
                if let Some(ch) = flows.get_mut(&id) {
                    ch.eof = true;
                    ch.error |= matches!(event, Event::Reset { .. });
                    ch.wake(wakes);
                    if ch.abandoned.is_none() {
                        continue;
                    }
                    flows.remove(&id);
                }
                let _ = conn.release(id);
            }
            Event::Closed => return Err("remote closed Streams".into()),
        }
    }
    Ok(ready)
}
