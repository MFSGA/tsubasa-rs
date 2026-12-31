//! The local active set and the requested reverse-direction cap are
//! independent. An acknowledgement confirms the version. Use counters
//! to observe actual routing.
use super::*;

pub(super) const FEW: u8 = 0x40;
const CARRY: u8 = 0x12;

impl Session {
    /// Effective cap for this sender, zero when unrestricted. Fewer paths
    /// can be active due to sample count, estimated delay or path failure.
    pub fn path_limit(&self) -> usize {
        self.routes.limit()
    }

    /// Ask the responder to limit the paths carrying its traffic, including
    /// when the client opens multiple flows to one server port. Zero lifts
    /// this request. The peer still applies its local policy.
    pub fn request_peer_path_limit(&mut self, count: usize) -> R<()> {
        if !self.initiator || count > PATHS {
            return Err("invalid peer path limit".into());
        }
        self.routes.requested = Some(count);
        self.routes
            .declaration
            .publish(CARRY, &[FEW | count as u8], Instant::now());
        Ok(())
    }

    /// The latest requested count when the peer has acknowledged that
    /// version. Returns None while pending or before the first request.
    pub fn confirmed_peer_path_limit(&self) -> Option<usize> {
        self.routes
            .requested
            .filter(|_| self.routes.declaration.deadline().is_none())
    }

    pub(in crate::session) fn inherit_path_limits(&mut self, old: &Self) -> R<()> {
        if !self.routes.configured && old.routes.configured {
            self.limit_paths(old.routes.carry)?;
        }
        if self.routes.requested.is_none()
            && let Some(n) = old.routes.requested
        {
            self.request_peer_path_limit(n)?;
        }
        Ok(())
    }
}

#[test]
fn request_tracks_confirmations_without_overwriting_local_or_new_session_limits() {
    let (mut a, mut b) = migration::streams_pair();
    assert!(b.request_peer_path_limit(1).is_err());
    assert!(a.request_peer_path_limit(PATHS + 1).is_err());
    a.limit_paths(2).unwrap();
    b.limit_paths(3).unwrap();
    a.request_peer_path_limit(1).unwrap();
    let t = Instant::now();
    let mut keep = vec![3];
    a.ask_on_data(&mut keep, t);
    assert_eq!(a.path_limit(), 2);
    b.receive(&a.tx.seal(&keep).unwrap()).unwrap();
    assert_eq!(b.path_limit(), 1);
    let mut confirmation = vec![3];
    b.ask_on_data(&mut confirmation, t);
    a.request_peer_path_limit(0).unwrap();
    a.receive(&b.tx.seal(&confirmation).unwrap()).unwrap();
    assert_eq!(a.confirmed_peer_path_limit(), None);
    let mut clear = vec![3];
    a.ask_on_data(&mut clear, t);
    b.receive(&a.tx.seal(&clear).unwrap()).unwrap();
    assert_eq!(b.path_limit(), 3);
    let mut ack = vec![3];
    b.ask_on_data(&mut ack, t);
    a.receive(&b.tx.seal(&ack).unwrap()).unwrap();
    assert_eq!(a.confirmed_peer_path_limit(), Some(0));
    a.request_peer_path_limit(0).unwrap();
    assert_eq!(a.confirmed_peer_path_limit(), Some(0));
    let (mut next, mut other) = migration::streams_pair();
    next.inherit_path_limits(&a).unwrap();
    assert_eq!(next.path_limit(), 2);
    assert_eq!(next.confirmed_peer_path_limit(), None);
    assert_eq!(next.routes.requested, Some(0));
    other.limit_paths(0).unwrap();
    other.inherit_path_limits(&b).unwrap();
    assert_eq!(other.path_limit(), 0);
}

#[test]
fn limit_trace() {
    let mut entries = Routes::default();
    entries.entries.push(Route {
        open: true,
        ..Default::default()
    });
    let mut seen = std::collections::BTreeMap::new();
    for i in 0..1024u16 {
        let now = Instant::now();
        entries.evaluated = Some(now);
        entries.busy = Some(now);
        let [a, b] = (i + 1).to_be_bytes();
        entries.carry_field(
            &crate::Field {
                tag: CARRY,
                value: &[a, b, FEW | (i % 3) as u8],
            },
            &mut seen,
        );
        let us = [0, 249999, 250000, 250001, u64::from(i) * 1237 % 450000][i as usize % 5];
        entries.evaluate(now + Duration::from_micros(us));
        println!(
            "cap {i} {} {}",
            entries.limit(),
            entries.evaluated.unwrap().duration_since(now).as_micros()
        );
    }
}

#[test]
fn stream_handover_redeclares_requested_limit_on_the_new_transport() {
    let (old, _) = migration::streams_pair();
    let mut host = StreamPeer::new(7, old, 25).unwrap();
    host.limit_paths(2).unwrap();
    host.request_peer_path_limit(1).unwrap();
    let (next, _) = migration::streams_pair();
    host.replace(&7, next, Instant::now()).unwrap();
    assert_eq!(host.session().path_limit(), 2);
    assert_eq!(host.session().routes.requested, Some(1));
    assert!(host.session().routes.declaration.deadline().is_some());
    let (mut explicit, _) = migration::streams_pair();
    explicit.limit_paths(1).unwrap();
    explicit.request_peer_path_limit(2).unwrap();
    host.replace(&7, explicit, Instant::now()).unwrap();
    assert_eq!(host.session().path_limit(), 1);
    assert_eq!(host.session().routes.requested, Some(2));
}
