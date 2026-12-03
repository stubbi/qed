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

/// Reading API calls: every `GET /api/v1/*`, `POST /api/v1/statements/find`, and one per
/// reference or statement of a batch read (`POST /api/v1/theorems/batch`,
/// `POST /api/v1/statements/find/batch`).
pub const READ: Limit = Limit {
    name: "read",
    limit: 600,
    window: 60,
};
/// Lean checks through PISA (`POST /api/v1/check`, MCP `check_lean`).
pub const CHECK: Limit = Limit {
    name: "check",
    limit: 10,
    window: 60,
};
/// Submissions (site, API and MCP together).
pub const SUBMIT: Limit = Limit {
    name: "submit",
    limit: 20,
    window: 3600,
};
/// MCP requests of any kind; `get_theorems` and `find_statements` count one per reference or
/// statement.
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

/// Where the limiter reads the time. A server uses [`SystemClock`]; a test that counts requests
/// uses a fixed clock, so that no window ends in the middle of it.
pub trait Clock: Send + Sync {
    /// Seconds since 1970.
    fn now(&self) -> u64;
}

/// The system's clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

pub struct RateLimiter {
    windows: Mutex<Windows>,
    clock: Box<dyn Clock>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        RateLimiter::with_clock(Box::new(SystemClock))
    }
}

impl RateLimiter {
    /// A limiter that reads the time from `clock`.
    pub fn with_clock(clock: Box<dyn Clock>) -> Self {
        RateLimiter {
            windows: Mutex::new(Windows::new()),
            clock,
        }
    }

    /// Count one request from `client` against `limit`.
    pub fn hit(&self, limit: Limit, client: &str) -> Decision {
        self.hit_n(limit, client, 1)
    }

    /// Count `n` requests from `client` against `limit`, all or none: a batch that does not fit in
    /// what is left of the window takes nothing, and `remaining` says what is left.
    pub fn hit_n(&self, limit: Limit, client: &str, n: u32) -> Decision {
        let now = self.clock.now();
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
        if e.1.saturating_add(n) > limit.limit {
            return Decision {
                allowed: false,
                limit: limit.limit,
                remaining: limit.limit.saturating_sub(e.1),
                reset,
            };
        }
        e.1 += n;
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

    /// A clock that stays at one second.
    struct Fixed(u64);

    impl Clock for Fixed {
        fn now(&self) -> u64 {
            self.0
        }
    }

    #[test]
    fn refuses_after_the_limit() {
        let r = RateLimiter::with_clock(Box::new(Fixed(1_000_000)));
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

    #[test]
    fn a_batch_counts_all_or_nothing() {
        let r = RateLimiter::with_clock(Box::new(Fixed(1_000_000)));
        let l = Limit {
            name: "t",
            limit: 10,
            window: 3600,
        };
        let d = r.hit_n(l, "a", 7);
        assert!(d.allowed);
        assert_eq!(d.remaining, 3);
        // Four do not fit in the three left: nothing is taken, and three are still left.
        let d = r.hit_n(l, "a", 4);
        assert!(!d.allowed);
        assert_eq!(d.remaining, 3);
        assert!(r.hit_n(l, "a", 3).allowed);
        let d = r.hit(l, "a");
        assert!(!d.allowed);
        assert_eq!(d.remaining, 0);
    }

    #[test]
    fn a_new_window_starts_counting_again() {
        let l = Limit {
            name: "t",
            limit: 1,
            window: 60,
        };
        let r = RateLimiter::with_clock(Box::new(Fixed(120)));
        assert!(r.hit(l, "a").allowed);
        assert!(!r.hit(l, "a").allowed);
        assert_eq!(r.hit(l, "a").reset, 60);
        // The same counts carried into a limiter whose clock is a minute later.
        let later = RateLimiter {
            windows: Mutex::new(r.windows.into_inner().unwrap_or_default()),
            clock: Box::new(Fixed(180)),
        };
        assert!(later.hit(l, "a").allowed);
    }
}
