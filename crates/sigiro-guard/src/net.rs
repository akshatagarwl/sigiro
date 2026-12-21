//! How far an address reaches, and URLs that must use HTTPS.
//!
//! A listener without authentication may use only a loopback or a tailnet
//! address: [`Reach::of`] says which an address is. Every spelling of "all
//! interfaces" (`0.0.0.0`, `::`, `::ffff:0.0.0.0`) is [`Reach::Wider`].

use std::net::{IpAddr, SocketAddr};

use crate::Refusal;

/// Who can reach an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// This machine only.
    Loopback,
    /// Machines on the same Tailscale network: `100.64.0.0/10` and
    /// `fd7a:115c:a1e0::/48`.
    Tailnet,
    /// Anything else, including every interface at once.
    Wider,
}

impl Reach {
    pub fn of(ip: IpAddr) -> Self {
        let ip = ip.to_canonical();
        if ip.is_loopback() {
            return Self::Loopback;
        }
        let tailnet = match ip {
            IpAddr::V4(v4) => {
                let [first, second, ..] = v4.octets();
                first == 100 && second & 0b1100_0000 == 0b0100_0000
            }
            IpAddr::V6(v6) => v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        };
        if tailnet { Self::Tailnet } else { Self::Wider }
    }
}

/// Refuse an unauthenticated listener on `address` unless it stays on this
/// machine or the tailnet. `what` names the listener in the refusal.
pub fn local_listener(what: &str, address: SocketAddr) -> Result<(), Refusal> {
    match Reach::of(address.ip()) {
        Reach::Loopback | Reach::Tailnet => Ok(()),
        Reach::Wider => Err(Refusal::NotLocal {
            what: what.to_string(),
            address: address.to_string(),
        }),
    }
}

/// Whether `ip` means every interface, in any of its spellings.
pub fn is_wildcard(ip: IpAddr) -> bool {
    ip.to_canonical().is_unspecified()
}

/// Parse the URL in setting `name`, refusing plain HTTP except to loopback.
pub fn https_url(name: &str, value: &str) -> Result<url::Url, Refusal> {
    let parsed = url::Url::parse(value).map_err(|error| Refusal::InvalidUrl {
        name: name.to_string(),
        reason: error.to_string(),
    })?;
    let loopback = match parsed.host() {
        Some(url::Host::Domain("localhost")) => true,
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    };
    if parsed.scheme() != "https" && !loopback {
        return Err(Refusal::InsecureUrl {
            name: name.to_string(),
        });
    }
    Ok(parsed)
}
