//! Rate limits per client address, as fixed windows kept in memory.
//!
//! Each `qed-web` process counts on its own, so with two replicas a client gets up to twice the
//! limit. That is acceptable for these limits; a shared counter in Postgres is the next step if
//! it stops being so.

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

/// Reading API calls (`GET /api/v1/*`, MCP read tools).
pub const READ: Limit = Limit {
    name: "read",
    limit: 600,
    window: 60,
};
/// Draft uploads per account and sign-in attempts per client.
pub const SUBMIT: Limit = Limit {
    name: "submit",
    limit: 20,
    window: 3600,
};
/// MCP requests of any kind.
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

impl RateLimiter {
    /// Whether `client` has requests left under `limit`, without counting one.
    pub fn peek(&self, limit: Limit, client: &str) -> Decision {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let start = now - now % limit.window;
        let reset = start + limit.window - now;
        let used = self
            .windows
            .lock()
            .ok()
            .and_then(|map| {
                map.get(&(limit.name, client.to_string()))
                    .filter(|(s, _)| *s == start)
                    .map(|(_, n)| *n)
            })
            .unwrap_or(0);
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
        // Peeking counts nothing.
        assert!(!r.peek(l, "a").allowed);
        for _ in 0..5 {
            assert!(r.peek(l, "c").allowed);
        }
        assert_eq!(r.hit(l, "c").remaining, 1);
    }
}
