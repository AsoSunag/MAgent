//! Week 6, design decision 17, point 5: rate limits per client address.
//!
//! Two limits, each a sliding window of one minute per address, kept in
//! memory (a restart forgets them, which is fine for slowing guessers down):
//!
//! - `POST /join` allows [`JOIN_TRIES_PER_MINUTE`] tries, whatever their
//!   outcome, so a join code cannot be guessed.
//! - A bearer token or a sign-in the board does not know counts as a
//!   failure; after [`FAILED_TOKENS_PER_MINUTE`] of them, every request
//!   from that address that sends a token, and every sign-in, is answered
//!   429 until the oldest failure leaves the window. Loopback addresses are
//!   left out: whoever is on the board's machine is past the network, and a
//!   misconfigured local worker must not lock out the others.
//!
//! An IPv6 client is counted by its /64, the smallest network a host is
//! usually given, so it cannot reset its window by moving to another
//! address in its own network.
//!
//! The address is the TCP peer's, unless the peer is a proxy named with
//! `board serve --trusted-proxy`: then it is the last address in the
//! proxy's `X-Forwarded-For`, which the proxy must overwrite rather than
//! pass on (Caddy's `reverse_proxy` does; see `docker/Caddyfile`).

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use axum::extract::ConnectInfo;
use axum::http::request::Parts;
use time::{Duration, OffsetDateTime};

/// How many times one address may try `POST /join` in a minute.
pub const JOIN_TRIES_PER_MINUTE: usize = 5;
/// How many unknown tokens one address may send in a minute before its
/// token requests are refused.
pub const FAILED_TOKENS_PER_MINUTE: usize = 5;
/// The window both limits count over.
const WINDOW: Duration = Duration::minutes(1);
/// The most addresses a limiter tracks. Past it, addresses with nothing in
/// the window are forgotten first; if all are busy, the map is cleared
/// rather than grown without bound.
const MAX_ADDRESSES: usize = 10_000;

/// A network: an address and a prefix length, such as `10.0.0.0/8` or a
/// single address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, canonical(ip)) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

impl FromStr for Cidr {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let (addr, prefix) = match s.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix)),
            None => (s, None),
        };
        let addr: IpAddr = addr
            .parse()
            .map_err(|_| format!("{s:?} is not an IP address or network"))?;
        let addr = canonical(addr);
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            None => max,
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| format!("{s:?}: the prefix length must be 0 to {max}"))?,
        };
        Ok(Cidr { addr, prefix })
    }
}

/// An IPv4 address mapped into IPv6 (`::ffff:a.b.c.d`) as the IPv4 one, so
/// a dual-stack listener counts one client once.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

/// The key a limiter counts `ip` under: an IPv4 address as itself, an
/// IPv6 address by its /64.
fn bucket(ip: IpAddr) -> IpAddr {
    match canonical(ip) {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & !u128::from(u64::MAX)).into()),
        v4 => v4,
    }
}

/// Who sent a request, for the limits: the client's address as far as the
/// board can tell, or `None` for a request with no peer address (one handed
/// to the router in-process, as the tests do).
pub fn client_address(parts: &Parts, trusted: &[Cidr]) -> Option<IpAddr> {
    let peer = canonical(parts.extensions.get::<ConnectInfo<SocketAddr>>()?.0.ip());
    if !trusted.iter().any(|net| net.contains(peer)) {
        if parts.headers.contains_key("x-forwarded-for") {
            warn_untrusted_forwarder(peer);
        }
        return Some(peer);
    }
    // The proxy appends the address it saw last; anything before it came
    // from the client and proves nothing.
    let forwarded = parts
        .headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|a| a.trim().parse::<IpAddr>().ok())
        .next_back();
    Some(forwarded.map_or(peer, canonical))
}

/// Whether the request's TCP peer is one of the `trusted` proxies, so what
/// it says in `X-Forwarded-*` headers can be believed. `false` for a
/// request with no peer address.
pub fn from_trusted_proxy(parts: &Parts, trusted: &[Cidr]) -> bool {
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| {
            let peer = canonical(peer.0.ip());
            trusted.iter().any(|net| net.contains(peer))
        })
}

/// Say once per process that a peer the board does not trust sent
/// `X-Forwarded-For`. If that peer is the TLS proxy, every client behind it
/// shares the proxy's address, so one client's bad tokens get all of them
/// 429; the fix is `--trusted-proxy`. A client can send the header itself,
/// so this is a hint, never acted on.
fn warn_untrusted_forwarder(peer: IpAddr) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            %peer,
            "X-Forwarded-For from a peer that is not a --trusted-proxy; it is ignored and the \
             limits count the peer's address. If this peer is the board's TLS proxy, pass \
             --trusted-proxy {peer}, or all clients behind it share one limit"
        );
    }
}

/// One sliding-window limit per address.
#[derive(Debug)]
pub struct Limiter {
    max: usize,
    hits: Mutex<HashMap<IpAddr, VecDeque<OffsetDateTime>>>,
}

impl Limiter {
    pub fn new(max: usize) -> Limiter {
        Limiter {
            max,
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// Count one try from `ip` at `now`, if the window has room. Returns
    /// how long to wait, in whole seconds, if it has not.
    pub fn try_hit(&self, ip: IpAddr, now: OffsetDateTime) -> Result<(), u64> {
        let ip = bucket(ip);
        let mut hits = self.hits.lock().unwrap_or_else(PoisonError::into_inner);
        let wait = Self::wait(&mut hits, self.max, ip, now);
        if wait.is_none() {
            Self::make_room(&mut hits, ip, now);
            hits.entry(ip).or_default().push_back(now);
        }
        wait.map_or(Ok(()), Err)
    }

    /// How long `ip` must wait, in whole seconds, if its window is full.
    pub fn blocked(&self, ip: IpAddr, now: OffsetDateTime) -> Option<u64> {
        let ip = bucket(ip);
        let mut hits = self.hits.lock().unwrap_or_else(PoisonError::into_inner);
        Self::wait(&mut hits, self.max, ip, now)
    }

    /// Count one failure from `ip` at `now`, full window or not.
    pub fn record(&self, ip: IpAddr, now: OffsetDateTime) {
        let ip = bucket(ip);
        let mut hits = self.hits.lock().unwrap_or_else(PoisonError::into_inner);
        Self::make_room(&mut hits, ip, now);
        let entry = hits.entry(ip).or_default();
        entry.push_back(now);
        while entry.len() > self.max {
            entry.pop_front();
        }
    }

    fn wait(
        hits: &mut HashMap<IpAddr, VecDeque<OffsetDateTime>>,
        max: usize,
        ip: IpAddr,
        now: OffsetDateTime,
    ) -> Option<u64> {
        let entry = hits.get_mut(&ip)?;
        while entry.front().is_some_and(|t| *t + WINDOW <= now) {
            entry.pop_front();
        }
        if entry.len() < max {
            return None;
        }
        let oldest = *entry.front()?;
        let left = (oldest + WINDOW - now).whole_seconds();
        Some(u64::try_from(left).unwrap_or(0).max(1))
    }

    fn make_room(
        hits: &mut HashMap<IpAddr, VecDeque<OffsetDateTime>>,
        ip: IpAddr,
        now: OffsetDateTime,
    ) {
        if hits.len() < MAX_ADDRESSES || hits.contains_key(&ip) {
            return;
        }
        hits.retain(|_, times| times.back().is_some_and(|t| *t + WINDOW > now));
        if hits.len() >= MAX_ADDRESSES {
            hits.clear();
        }
    }
}

/// The two limits a board keeps, and the proxies it trusts to name the
/// client.
#[derive(Debug)]
pub struct Limits {
    pub join: Limiter,
    pub failed_tokens: Limiter,
    pub trusted_proxies: Vec<Cidr>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            join: Limiter::new(JOIN_TRIES_PER_MINUTE),
            failed_tokens: Limiter::new(FAILED_TOKENS_PER_MINUTE),
            trusted_proxies: Vec::new(),
        }
    }
}

/// Whether failed tokens from this address count: not from loopback, and
/// not from an in-process caller.
pub fn counts_failures(ip: Option<IpAddr>) -> Option<IpAddr> {
    ip.filter(|ip| !ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000 + secs).unwrap()
    }

    #[test]
    fn a_network_contains_its_addresses() {
        let net: Cidr = "172.16.0.0/12".parse().unwrap();
        assert!(net.contains("172.20.1.2".parse().unwrap()));
        assert!(!net.contains("172.32.0.1".parse().unwrap()));
        assert!(net.contains("::ffff:172.20.1.2".parse().unwrap()));
        let one: Cidr = "10.1.2.3".parse().unwrap();
        assert!(one.contains("10.1.2.3".parse().unwrap()));
        assert!(!one.contains("10.1.2.4".parse().unwrap()));
        let all: Cidr = "0.0.0.0/0".parse().unwrap();
        assert!(all.contains("8.8.8.8".parse().unwrap()));
        let v6: Cidr = "fd00::/8".parse().unwrap();
        assert!(v6.contains("fd12::1".parse().unwrap()));
        assert!("10.0.0.0/33".parse::<Cidr>().is_err());
        assert!("board".parse::<Cidr>().is_err());
    }

    #[test]
    fn the_window_slides() {
        let limiter = Limiter::new(2);
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let other: IpAddr = "192.0.2.2".parse().unwrap();
        assert_eq!(limiter.try_hit(ip, at(0)), Ok(()));
        assert_eq!(limiter.try_hit(ip, at(10)), Ok(()));
        assert_eq!(limiter.try_hit(ip, at(20)), Err(40));
        assert_eq!(limiter.try_hit(other, at(20)), Ok(()));
        // The refused try did not count: at 60 the first one has left.
        assert_eq!(limiter.try_hit(ip, at(60)), Ok(()));
        assert_eq!(limiter.blocked(ip, at(61)), Some(9));
        assert_eq!(limiter.blocked(ip, at(70)), None);
    }

    #[test]
    fn failures_block_once_the_window_is_full() {
        let limiter = Limiter::new(3);
        let ip: IpAddr = "198.51.100.7".parse().unwrap();
        for s in 0..5 {
            limiter.record(ip, at(s));
        }
        // Only the newest three are kept: 2, 3 and 4.
        assert_eq!(limiter.blocked(ip, at(5)), Some(57));
        assert_eq!(limiter.blocked(ip, at(62)), None);
    }

    #[test]
    fn an_ipv6_network_shares_one_window() {
        let limiter = Limiter::new(2);
        let one: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let same_net: IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
        let next_net: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(limiter.try_hit(one, at(0)), Ok(()));
        assert_eq!(limiter.try_hit(same_net, at(1)), Ok(()));
        assert_eq!(limiter.try_hit(same_net, at(2)), Err(58));
        assert_eq!(limiter.blocked(one, at(2)), Some(58));
        assert_eq!(limiter.try_hit(next_net, at(2)), Ok(()));
        // An IPv4 client is still counted by its own address.
        limiter.record("192.0.2.1".parse().unwrap(), at(3));
        assert_eq!(limiter.blocked("192.0.2.2".parse().unwrap(), at(3)), None);
    }
}
