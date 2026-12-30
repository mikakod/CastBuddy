//! Who is asking, how often, and what gets written down about it.
//!
//! The log is meant for troubleshooting, so it stays short: the first request
//! of a viewer session is one line, the thousands of playlist and segment
//! requests after it are none. Nothing a visitor sends can grow the log or
//! the memory of the daemon without limit.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use ipnet::IpNet;

use crate::config::parse_network;

/// Requests per second and address on the share listener. One low-latency
/// viewer needs about 20, and a whole household (or everybody, behind Docker
/// Desktop) can share one address - so this is there to stop floods, not to
/// be noticed by viewers.
pub const SHARE_LIMIT: Allowance = Allowance {
    rate: 500.0,
    burst: 1000.0,
};

/// The visitor's address, resolved once per request (see `server`).
#[derive(Clone, Copy, Debug)]
pub struct ClientIp(pub IpAddr);

impl std::fmt::Display for ClientIp {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Reverse proxies whose `X-Forwarded-For` header is believed. A proxy on
/// this machine always is; from anywhere else the header is just something
/// the visitor typed, and trusting it would let them pick the address that
/// ends up in the log and the rate limiter.
pub struct TrustedProxies(Vec<IpNet>);

impl TrustedProxies {
    pub fn new(configured: &[String]) -> Self {
        Self(configured.iter().filter_map(|s| parse_network(s)).collect())
    }

    pub fn trusts(&self, ip: IpAddr) -> bool {
        ip.is_loopback() || self.0.iter().any(|net| net.contains(&ip))
    }

    /// Proxies append the address they saw, so the list is read from its end:
    /// the first address that is not one of our proxies is the visitor.
    /// Everything before it was sent by the visitor and proves nothing.
    pub fn client_ip(&self, headers: &HeaderMap, peer: IpAddr) -> ClientIp {
        let mut client = peer.to_canonical();
        // Several header lines form one list, in order.
        let hops: Vec<&str> = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .collect();
        for hop in hops.iter().rev() {
            match parse_hop(hop) {
                Some(ip) if self.trusts(client) => client = ip,
                _ => break,
            }
        }
        ClientIp(client)
    }
}

/// `1.2.3.4`, `1.2.3.4:5678`, `2001:db8::1` or `[2001:db8::1]:443`.
fn parse_hop(hop: &str) -> Option<IpAddr> {
    let hop = hop.trim();
    hop.parse::<IpAddr>()
        .or_else(|_| hop.parse::<SocketAddr>().map(|a| a.ip()))
        .ok()
        .map(|ip| ip.to_canonical())
}

/// What counts as "one visitor": an IPv4 address, or the /64 every IPv6
/// connection gets to pick its addresses from.
pub fn visitor(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & (!0u128 << 64))),
    }
}

/// "Log the first event, then stay quiet for a while."
#[derive(Default)]
pub struct AccessLog {
    quiet_until: Mutex<HashMap<String, Instant>>,
}

impl AccessLog {
    const MAX_ENTRIES: usize = 10_000;

    /// True if this (kind, visitor, subject) was not logged within `cooldown`.
    /// `subject` must be something we know (a share id), never visitor input.
    pub fn first(&self, kind: &str, ip: ClientIp, subject: &str, cooldown: Duration) -> bool {
        let key = format!("{kind}|{}|{subject}", visitor(ip.0));
        let now = Instant::now();
        let mut map = self.quiet_until.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= Self::MAX_ENTRIES {
            map.retain(|_, until| *until > now);
            if map.len() >= Self::MAX_ENTRIES {
                map.clear(); // a few repeated lines are better than no bound
            }
        }
        match map.get(&key) {
            Some(until) if *until > now => false,
            _ => {
                map.insert(key, now + cooldown);
                true
            }
        }
    }
}

/// Lets `burst` events through at once and `rate` per second in the long run.
#[derive(Clone, Copy)]
pub struct Allowance {
    pub rate: f64,
    pub burst: f64,
}

/// How much of an `Allowance` is left.
pub struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    pub fn full(of: Allowance) -> Self {
        Self {
            tokens: of.burst,
            at: Instant::now(),
        }
    }

    /// Take one token; false = there is none.
    pub fn take(&mut self, of: Allowance) -> bool {
        let now = Instant::now();
        let refill = now.duration_since(self.at).as_secs_f64() * of.rate;
        self.tokens = (self.tokens + refill).min(of.burst);
        self.at = now;
        let ok = self.tokens >= 1.0;
        if ok {
            self.tokens -= 1.0;
        }
        ok
    }
}

/// Token bucket per visitor.
pub struct RateLimiter {
    buckets: Mutex<HashMap<IpAddr, Bucket>>,
    limit: Allowance,
}

impl RateLimiter {
    const MAX_BUCKETS: usize = 50_000;

    pub fn new(limit: Allowance) -> Self {
        Self {
            buckets: Mutex::new(HashMap::new()),
            limit,
        }
    }

    /// Take one token; false = answer 429.
    pub fn allow(&self, ip: ClientIp) -> bool {
        let now = Instant::now();
        let mut map = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= Self::MAX_BUCKETS {
            // A bucket that had time to fill up again says nothing anymore.
            let full_after = Duration::from_secs_f64(self.limit.burst / self.limit.rate);
            map.retain(|_, bucket| now.duration_since(bucket.at) < full_after);
            if map.len() >= Self::MAX_BUCKETS {
                map.clear();
            }
        }
        map.entry(visitor(ip.0))
            .or_insert_with(|| Bucket::full(self.limit))
            .take(self.limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> ClientIp {
        ClientIp(s.parse().unwrap())
    }

    fn resolve(proxies: &[&str], peer: &str, xff: &[&str]) -> String {
        let mut headers = HeaderMap::new();
        for line in xff {
            headers.append("x-forwarded-for", line.parse().unwrap());
        }
        let proxies: Vec<String> = proxies.iter().map(|s| s.to_string()).collect();
        TrustedProxies::new(&proxies)
            .client_ip(&headers, peer.parse().unwrap())
            .to_string()
    }

    #[test]
    fn a_visitor_cannot_choose_their_address() {
        // The proxy appends the real one last, whatever was sent before it.
        assert_eq!(
            resolve(&[], "127.0.0.1", &["6.6.6.6, 198.51.100.7, 203.0.113.9"]),
            "203.0.113.9"
        );
        // Same when the proxy adds a header line of its own (HAProxy).
        assert_eq!(
            resolve(&[], "127.0.0.1", &["6.6.6.6", "203.0.113.9"]),
            "203.0.113.9"
        );
        // Reached directly, the header is the visitor's own invention - also
        // from the LAN, where every device could send it.
        assert_eq!(resolve(&[], "203.0.113.50", &["9.9.9.9"]), "203.0.113.50");
        assert_eq!(resolve(&[], "192.168.1.5", &["9.9.9.9"]), "192.168.1.5");
        // Garbage never replaces an address we know.
        assert_eq!(resolve(&[], "127.0.0.1", &["fake\tline"]), "127.0.0.1");
        assert_eq!(resolve(&[], "127.0.0.1", &[]), "127.0.0.1");
    }

    #[test]
    fn configured_proxies_are_seen_through() {
        let caddy = &["172.18.0.0/16"];
        assert_eq!(
            resolve(caddy, "172.18.0.5", &["203.0.113.9"]),
            "203.0.113.9"
        );
        assert_eq!(
            resolve(caddy, "172.18.0.5", &["6.6.6.6, 203.0.113.9, 172.18.0.7"]),
            "203.0.113.9"
        );
        assert_eq!(resolve(caddy, "172.19.0.5", &["203.0.113.9"]), "172.19.0.5");
        // Notations seen in the wild.
        assert_eq!(resolve(&[], "::1", &["203.0.113.9:4711"]), "203.0.113.9");
        assert_eq!(resolve(&[], "::1", &["[2001:db8::1]:443"]), "2001:db8::1");
        assert_eq!(
            resolve(caddy, "::ffff:172.18.0.5", &["203.0.113.9"]),
            "203.0.113.9"
        );
    }

    #[test]
    fn rate_limiter_bursts_then_throttles() {
        let rl = RateLimiter::new(Allowance {
            rate: 1.0,
            burst: 3.0,
        });
        assert!((0..3).all(|_| rl.allow(ip("192.0.2.1"))));
        assert!(!rl.allow(ip("192.0.2.1")), "burst of 3 must be exhausted");
        assert!(rl.allow(ip("192.0.2.2")), "other addresses are unaffected");
        // All addresses of one IPv6 connection share a bucket.
        assert!((1..=3).all(|i| rl.allow(ip(&format!("2001:db8::{i}")))));
        assert!(!rl.allow(ip("2001:db8::4")));
        assert!(rl.allow(ip("2001:db8:0:1::1")));
    }

    #[test]
    fn access_log_dedups_within_cooldown() {
        let log = AccessLog::default();
        let minute = Duration::from_secs(60);
        assert!(log.first("watch", ip("1.2.3.4"), "share1", minute));
        assert!(!log.first("watch", ip("1.2.3.4"), "share1", minute));
        assert!(log.first("watch", ip("1.2.3.4"), "share2", minute));
        assert!(log.first("watch", ip("5.6.7.8"), "share1", minute));
        assert!(log.first("deny", ip("1.2.3.4"), "", Duration::ZERO));
        assert!(
            log.first("deny", ip("1.2.3.4"), "", Duration::ZERO),
            "cooldown over"
        );
    }

    #[test]
    fn memory_stays_bounded_under_a_flood() {
        let log = AccessLog::default();
        let rl = RateLimiter::new(Allowance {
            rate: 1.0,
            burst: 60.0,
        });
        for i in 0..120_000u32 {
            let ip = ClientIp(IpAddr::V4(i.into()));
            log.first("deny", ip, "", Duration::from_secs(300));
            rl.allow(ip);
        }
        assert!(log.quiet_until.lock().unwrap().len() <= AccessLog::MAX_ENTRIES);
        assert!(rl.buckets.lock().unwrap().len() <= RateLimiter::MAX_BUCKETS);
    }
}
