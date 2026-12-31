//! The native Streams subset of Mihomo's proxy and listener objects.
//! Deserialize the object, then call validate before binding or dialing.
use crate::session::Sizes;
use crate::transport::{ClientConfig, Datagrams, Link, ServerConfig, User};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fmt, io,
    net::IpAddr,
    time::Duration,
};
use zeroize::{Zeroize, Zeroizing};

pub const CLIENT_SCHEMA: &str = include_str!("../schemas/tsubasa-client.schema.json");
pub const SERVER_SCHEMA: &str = include_str!("../schemas/tsubasa-server.schema.json");
pub const SETTINGS_SCHEMA: &str = include_str!("../schemas/tsubasa-settings.schema.json");

/// Serialization is for writing an actual configuration. Debug output
/// intentionally omits the password.
#[derive(Clone, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Password(String);
impl Drop for Password {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}
impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}
impl Password {
    pub fn new(value: String) -> Self {
        Self(value)
    }
    async fn derive(&self, name: String) -> io::Result<User> {
        User::from_password(name, Zeroizing::new(self.0.clone())).await
    }
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}
fn mtu() -> u16 {
    1452
}
fn one() -> usize {
    1
}
fn enabled() -> bool {
    true
}
fn auto() -> String {
    "auto".to_owned()
}
fn keepalive() -> String {
    "15s".to_owned()
}
fn idle() -> String {
    "120s".to_owned()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type")]
pub enum ClientObject {
    #[serde(rename = "tsubasa")]
    Tsubasa(Proxy),
}

/// Use directly as the payload of an externally supplied `type: tsubasa`
/// discriminator in a proxy list.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Proxy {
    pub name: String,
    pub server: String,
    pub port: u16,
    pub password: Password,
    #[serde(default)]
    pub udp: bool,
    #[serde(default = "one")]
    pub paths: usize,
    #[serde(default = "keepalive")]
    pub keepalive: String,
    #[serde(default = "mtu")]
    pub mtu: u16,
    #[serde(default = "auto")]
    pub window: String,
    #[serde(default = "auto")]
    pub policy: String,
    #[serde(default = "enabled")]
    pub calibrate: bool,
    #[serde(default)]
    pub cc: bool,
}
impl Proxy {
    pub fn validate(&self) -> io::Result<ClientConfig> {
        if self.name.trim().is_empty()
            || self.password.0.is_empty()
            || self.port == 0
            || self.server.is_empty()
            || self
                .server
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
            || self.server.contains(['[', ']', '@', '/', '\\'])
            || self.server.contains(':') && self.server.parse::<std::net::Ipv6Addr>().is_err()
            || self
                .server
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_unspecified())
        {
            return Err(invalid(
                "invalid Tsubasa proxy name, server, port or password",
            ));
        }
        if !(1..=16).contains(&self.paths) {
            return Err(invalid("Tsubasa paths must be 1..=16"));
        }
        let mut link = link(self.mtu, &self.window, &self.policy, self.cc)?;
        link.calibrate = self.calibrate;
        if !self.udp {
            link.datagrams = Datagrams::Disabled;
        }
        Ok(ClientConfig {
            link,
            paths: self.paths,
            keepalive: duration(&self.keepalive, true)?,
        })
    }
    pub async fn key(&self) -> io::Result<Zeroizing<[u8; 32]>> {
        self.validate()?;
        Ok(self.password.derive(String::new()).await?.key)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type")]
pub enum ServerObject {
    #[serde(rename = "tsubasa")]
    Tsubasa(ListenerProfile),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ListenerProfile {
    pub name: String,
    pub listen: IpAddr,
    pub port: u16,
    #[serde(flatten)]
    pub settings: ServerSettings,
}
impl ListenerProfile {
    pub fn validate(&self) -> io::Result<ServerConfig> {
        if self.name.trim().is_empty() || self.port == 0 {
            return Err(invalid("invalid Tsubasa listener name or port"));
        }
        self.settings.validate()
    }
}

fn password<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Password>, D::Error> {
    Password::deserialize(d).map(Some)
}
/// Server applications can supply their own listen address and use only
/// these settings. A shared password maps to the empty user name.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct ServerSettings {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "password"
    )]
    pub password: Option<Password>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub users: BTreeMap<String, Password>,
    #[serde(default = "idle")]
    pub idle: String,
    #[serde(default = "mtu")]
    pub mtu: u16,
    #[serde(default = "auto")]
    pub window: String,
    #[serde(default = "auto")]
    pub policy: String,
    #[serde(default)]
    pub cc: bool,
}
impl ServerSettings {
    pub fn validate(&self) -> io::Result<ServerConfig> {
        let count = self.users.len() + usize::from(self.password.is_some());
        if !(1..=64).contains(&count)
            || self
                .users
                .keys()
                .any(|n| n.trim().is_empty() || n.chars().any(char::is_control))
        {
            return Err(invalid(
                "Tsubasa needs 1 to 64 credentials with nonempty user names",
            ));
        }
        let mut seen = HashSet::new();
        for value in self.password.iter().chain(self.users.values()) {
            if value.0.is_empty() || !seen.insert(&value.0) {
                return Err(invalid("empty or duplicate Tsubasa credentials"));
            }
        }
        Ok(ServerConfig {
            link: link(self.mtu, &self.window, &self.policy, self.cc)?,
            idle: duration(&self.idle, false)?,
            ..Default::default()
        })
    }
    /// Sequential derivation caps peak memory when loading many users.
    pub async fn derive_users(&self) -> io::Result<Vec<User>> {
        self.validate()?;
        let mut out = Vec::new();
        if let Some(p) = &self.password {
            out.push(p.derive(String::new()).await?);
        }
        for (name, p) in &self.users {
            out.push(p.derive(name.clone()).await?);
        }
        Ok(out)
    }
}
fn duration(s: &str, allow_zero: bool) -> io::Result<Duration> {
    if s == "0" && allow_zero {
        return Ok(Duration::ZERO);
    }
    let err = || invalid("expected a Tsubasa interval in integer ms, s, m or h");
    let i = s.find(|c: char| !c.is_ascii_digit()).ok_or_else(err)?;
    let (n, unit) = s.split_at(i);
    let n = n.parse::<u64>().map_err(|_| err())?;
    let scale = match unit {
        "ms" => 1,
        "s" => 1000,
        "m" => 60000,
        "h" => 3600000,
        _ => return Err(err()),
    };
    let ms = n.checked_mul(scale).ok_or_else(err)?;
    if ms == 0 && !allow_zero || ms > 86400000 * if allow_zero { 1 } else { 7 } {
        return Err(invalid("Tsubasa interval out of range"));
    }
    Ok(Duration::from_millis(ms))
}
fn link(mtu: u16, window: &str, policy: &str, cc: bool) -> io::Result<Link> {
    if !(508..=2048).contains(&mtu) {
        return Err(invalid("Tsubasa MTU must be 508..=2048"));
    }
    if policy != "auto" {
        return Err(invalid("only the auto window policy is supported"));
    }
    let (low, high) = match window {
        "auto" | "none" | "0" => (0, 0),
        value => {
            let err = || invalid("invalid Tsubasa IPv4 total length window");
            let (a, b) = value.split_once('-').ok_or_else(err)?;
            let parse = |s: &str| {
                s.bytes()
                    .all(|b| b.is_ascii_digit())
                    .then(|| s.parse::<u16>().ok())
                    .flatten()
                    .and_then(|n| n.checked_sub(28))
                    .ok_or_else(err)
            };
            let (a, b) = (parse(a)?, parse(b)?);
            if a > b || a == 0 || b >= mtu && a <= 64 {
                return Err(err());
            }
            (a, b)
        }
    };
    Ok(Link {
        sizes: Sizes {
            low,
            high,
            largest: mtu,
        },
        calibrate: false,
        datagrams: if cc {
            Datagrams::Inline
        } else {
            Datagrams::Packet
        },
    })
}
