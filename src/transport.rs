//! Asynchronous Tsubasa Streams over native Wire v2.
//!
//! The caller supplies credentials and owns DNS, authorization and dialing.
//! No address received in an OPEN is dialed by this module. A single I/O
//! task drives each client or listener. TCP writes use the Streams send
//! queue directly. Reads grant credit only as the application consumes data.
#![doc = include_str!("../docs/tokio.md")]
use crate::{
    relay::{heartbeat::Beat, prepare_wire},
    session::{HybridCache, HybridResponder, R, Session, Sizes, StreamPeer},
    streams::Event,
};
use rand_core::{OsRng, RngCore};
use std::{
    collections::{HashMap, VecDeque},
    io::{self, ErrorKind},
    net::{SocketAddr, UdpSocket},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::UdpSocket as AsyncSocket,
    sync::{Notify, mpsc},
};
use zeroize::Zeroizing;

mod client;
mod handle;
mod peer;
mod server;
pub use client::Client;
pub use handle::{Datagram, Stream};
use peer::{Driver, Shared};
pub use server::Listener;

/// How UDP flows may share a session. Packet mode falls back to inline
/// datagrams if the remote end only negotiated CapDatagram.
#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
pub enum Datagrams {
    Disabled,
    Inline,
    #[default]
    Packet,
}

#[derive(Default, Clone, Copy, Debug)]
pub struct Link {
    pub sizes: Sizes,
    pub calibrate: bool,
    pub datagrams: Datagrams,
}

impl Link {
    fn validate(self) -> io::Result<()> {
        let Sizes { largest, low, high } = self.sizes;
        let limit = if largest == 0 {
            crate::DEFAULT_WIRE
        } else {
            largest
        };
        if !(508..=2048).contains(&limit) || low > high || high >= limit && low <= 64 {
            return Err(invalid("invalid UDP packet size profile"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ClientConfig {
    pub link: Link,
    /// A zero duration suppresses keepalives.
    pub keepalive: Duration,
    /// Number of independently bound UDP paths, from 1 through 16.
    pub paths: usize,
}
impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            link: Link {
                calibrate: true,
                ..Default::default()
            },
            keepalive: Duration::from_secs(15),
            paths: 1,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct ServerConfig {
    pub link: Link,
    pub idle: Duration,
    pub max_sessions: usize,
}
impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            link: Link::default(),
            idle: Duration::from_secs(120),
            max_sessions: 128,
        }
    }
}

/// One named password, derived once when a configuration is built.
/// Multiple users must have distinct names and keys.
pub struct User {
    pub name: String,
    pub key: Zeroizing<[u8; 32]>,
}
impl User {
    pub async fn from_password(name: String, password: Zeroizing<String>) -> io::Result<Self> {
        if password.is_empty() {
            return Err(invalid("empty Tsubasa password"));
        }
        let key = tokio::task::spawn_blocking(move || crate::keys::derive_psk(password.as_bytes()))
            .await
            .map_err(io::Error::other)?
            .map_err(|_| invalid("password derivation failed"))?;
        Ok(Self { name, key })
    }
}

/// The target is the untrusted host:port from an authenticated OPEN.
pub struct Incoming {
    pub user: Arc<str>,
    pub source: SocketAddr,
    pub target: String,
    pub flow: Flow,
}
pub enum Flow {
    Tcp(Stream),
    Udp(Datagram),
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidInput, reason)
}
fn closed() -> io::Error {
    io::Error::new(ErrorKind::ConnectionReset, "Tsubasa session closed")
}
fn protocol(err: Box<dyn std::error::Error + Send + Sync>) -> io::Error {
    match err.downcast::<io::Error>() {
        Ok(e) => *e,
        Err(err) => io::Error::new(ErrorKind::InvalidData, err),
    }
}
fn async_socket(socket: &UdpSocket) -> io::Result<AsyncSocket> {
    socket.set_nonblocking(true)?;
    AsyncSocket::from_std(socket.try_clone()?)
}
const BATCH: usize = 32;
