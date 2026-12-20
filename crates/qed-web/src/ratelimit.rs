//! Rate limits as fixed windows kept in memory: per client address for requests without a
//! credential, and per account, at the account's own limit, for requests with one
//! (`crate::account_limits`).
//!
//! Each `qed-web` process counts on its own, so with two replicas a client gets up to twice the
//! limit. That is acceptable for these limits. A limit of something QED keeps a row of (drafts,
//! batch items, uploads) is counted from those rows instead, so it holds across replicas.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// A limit: `limit` requests per `window` seconds.
#[derive(Debug, Clone, Copy)]
pub struct Limit {
    pub name: &'static str,
    pub limit: u32,
    pub window: u64,
}

/// Reading API calls without a credential (`GET /api/v1/*`), per address, and failed
/// authentications per address. A request with a current credential counts against its account
/// (`crate::api::read_limits`).
pub const READ: Limit = Limit {
    name: "read",
    limit: 600,
    window: 60,
};
/// Sign-in attempts per client. Draft uploads count against their account's limit
/// (`crate::account_limits::draft`).
pub const SUBMIT: Limit = Limit {
    name: "submit",
    limit: 20,
    window: 3600,
};
/// MCP requests of any kind without a credential, per address. A request with one counts against
/// its account (`crate::account_limits::mcp`).
pub const MCP: Limit = Limit {
    name: "mcp",
    limit: 300,
    window: 60,
};
/// Witness runs posted by one address.
pub const WITNESS: Limit = Limit {
    name: "witness",
    limit: 120,
    window: 3600,
};

/// The outcome of one request against a limit, for the `RateLimit-*` headers.
#[derive(Debug, Clone, Copy)]
pub struct Decision {
    pub allowed: bool,
    pub limit: u32,
    pub remaining: u32,
    /// Seconds until the window resets.
    pub reset: u64,
}

impl Decision {
    /// `RateLimit-Limit`, `RateLimit-Remaining`, `RateLimit-Reset` and, when refused, `Retry-After`.
    pub fn headers(&self) -> Vec<(&'static str, String)> {
        let mut h = vec![
            ("ratelimit-limit", self.limit.to_string()),
            ("ratelimit-remaining", self.remaining.to_string()),
            ("ratelimit-reset", self.reset.to_string()),
        ];
        if !self.allowed {
            h.push(("retry-after", self.reset.max(1).to_string()));
        }
        h
    }
}

/// (limit name, client) to (window start, count).
type Windows = HashMap<(&'static str, String), (u64, u32)>;

#[derive(Default)]
pub struct RateLimiter {
    windows: Mutex<Windows>,
}

fn window_start(window: u64) -> (u64, u64) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let start = now - now % window;
    (start, start + window - now)
}

impl RateLimiter {
    /// How many requests `client` made against `limit` in the current window, without counting
    /// one.
    pub fn count(&self, limit: Limit, client: &str) -> u32 {
        let (start, _) = window_start(limit.window);
        let Ok(map) = self.windows.lock() else {
            return 0;
        };
        map.get(&(limit.name, client.to_string()))
            .filter(|(s, _)| *s == start)
            .map_or(0, |(_, n)| *n)
    }

    /// What [`RateLimiter::hit`] would decide, without counting the request.
    pub fn peek(&self, limit: Limit, client: &str) -> Decision {
        let (_, reset) = window_start(limit.window);
        let used = self.count(limit, client);
        Decision {
            allowed: used < limit.limit,
            limit: limit.limit,
            remaining: limit.limit.saturating_sub(used),
            reset,
        }
    }

    /// Count one request from `client` against `limit`.
    pub fn hit(&self, limit: Limit, client: &str) -> Decision {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let start = now - now % limit.window;
        let reset = start + limit.window - now;
        let Ok(mut map) = self.windows.lock() else {
            return Decision {
                allowed: true,
                limit: limit.limit,
                remaining: limit.limit,
                reset,
            };
        };
        if map.len() > 100_000 {
            map.retain(|_, (s, _)| *s >= start);
        }
        let e = map
            .entry((limit.name, client.to_string()))
            .or_insert((start, 0));
        if e.0 != start {
            *e = (start, 0);
        }
        if e.1 >= limit.limit {
            return Decision {
                allowed: false,
                limit: limit.limit,
                remaining: 0,
                reset,
            };
        }
        e.1 += 1;
        Decision {
            allowed: true,
            limit: limit.limit,
            remaining: limit.limit - e.1,
            reset,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_after_the_limit() {
        let r = RateLimiter::default();
        let l = Limit {
            name: "t",
            limit: 2,
            window: 3600,
        };
        assert!(r.hit(l, "a").allowed);
        assert!(r.hit(l, "a").allowed);
        let d = r.hit(l, "a");
        assert!(!d.allowed);
        assert_eq!(d.remaining, 0);
        assert!(r.hit(l, "b").allowed);
        assert!(d.headers().iter().any(|(k, _)| *k == "retry-after"));
    }

    /// A peek counts nothing; a limit raised within a window takes the count so far.
    #[test]
    fn a_peek_counts_nothing_and_a_raised_limit_keeps_the_count() {
        let r = RateLimiter::default();
        let l = Limit {
            name: "t",
            limit: 2,
            window: 3600,
        };
        assert!(r.peek(l, "a").allowed);
        assert_eq!(r.count(l, "a"), 0);
        r.hit(l, "a");
        r.hit(l, "a");
        assert_eq!(r.count(l, "a"), 2);
        assert!(!r.peek(l, "a").allowed);
        assert_eq!(r.count(l, "a"), 2);
        let raised = Limit { limit: 3, ..l };
        let d = r.hit(raised, "a");
        assert!(d.allowed);
        assert_eq!((d.limit, d.remaining), (3, 0));
        assert!(!r.hit(raised, "a").allowed);
    }
}
