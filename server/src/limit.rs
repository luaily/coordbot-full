//! Rate limits: one token bucket per kind of request and caller, in memory.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use axum::http::HeaderMap;

const MAX_CALLERS: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Everything one authorized PC does.
    Pc,
    /// Requests with a wrong token, per address.
    BadToken,
    /// Starting a sign-in or connecting a PC, per address.
    Start,
    /// A PC waiting for approval, per address.
    Poll,
    /// Typing in codes, per account.
    Code,
    /// Asking for a repository's project, per account.
    Join,
    /// Changes and downloads on the dashboard, per account.
    Dashboard,
}

impl Kind {
    /// (how many at once, how many per second after that)
    fn rate(self) -> (f64, f64) {
        match self {
            Kind::Pc => (120.0, 10.0),
            Kind::BadToken => (30.0, 0.5),
            Kind::Start => (20.0, 0.2),
            Kind::Poll => (60.0, 2.0),
            Kind::Code => (10.0, 1.0 / 60.0),
            Kind::Join => (20.0, 0.2),
            Kind::Dashboard => (30.0, 0.5),
        }
    }
}

#[derive(Default)]
pub struct Limiter(Mutex<HashMap<(Kind, String), (f64, Instant)>>);

impl Limiter {
    /// Counts one request. False: too many.
    pub fn allow(&self, kind: Kind, caller: &str) -> bool {
        self.take(kind, caller, 1.0)
    }

    /// Would one be allowed? Counts nothing.
    pub fn has_room(&self, kind: Kind, caller: &str) -> bool {
        self.take(kind, caller, 0.0)
    }

    fn take(&self, kind: Kind, caller: &str, cost: f64) -> bool {
        let (burst, per_second) = kind.rate();
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if all.len() >= MAX_CALLERS {
            all.retain(|(k, _), (left, at)| {
                let (burst, per_second) = k.rate();
                *left + at.elapsed().as_secs_f64() * per_second < burst
            });
            if all.len() >= MAX_CALLERS {
                all.clear(); // memory matters more than a few forgotten counts
            }
        }
        let now = Instant::now();
        let (left, at) = all
            .entry((kind, caller.to_string()))
            .or_insert((burst, now));
        *left = (*left + at.elapsed().as_secs_f64() * per_second).min(burst);
        *at = now;
        let ok = *left >= 1.0;
        if ok {
            *left -= cost;
        }
        ok
    }
}

/// The caller's address. The server listens on loopback only, so this header can only come from
/// the tunnel, which sets it itself. IPv6 callers are counted per /64, the smallest network
/// a customer gets.
pub fn caller(headers: &HeaderMap) -> String {
    let ip = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<IpAddr>().ok());
    match ip {
        Some(IpAddr::V6(ip)) => {
            let s = ip.segments();
            format!("{:x}:{:x}:{:x}:{:x}", s[0], s[1], s[2], s[3])
        }
        Some(IpAddr::V4(ip)) => ip.to_string(),
        None => "local".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_caller_has_its_own_budget() {
        let l = Limiter::default();
        for _ in 0..10 {
            assert!(l.has_room(Kind::Code, "a"));
            assert!(l.allow(Kind::Code, "a"));
        }
        assert!(!l.allow(Kind::Code, "a"));
        assert!(!l.has_room(Kind::Code, "a"));
        assert!(l.allow(Kind::Code, "b"));
        assert!(l.allow(Kind::Start, "a"));
    }

    #[test]
    fn addresses() {
        let of = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert("cf-connecting-ip", v.parse().unwrap());
            caller(&h)
        };
        assert_eq!(of("203.0.113.9"), "203.0.113.9");
        assert_eq!(of("2001:db8:1:2:3::4"), of("2001:db8:1:2:ffff::1"));
        assert_ne!(of("2001:db8:1:2::1"), of("2001:db8:1:3::1"));
        assert_eq!(of("junk"), "local");
        assert_eq!(caller(&HeaderMap::new()), "local");
    }
}
