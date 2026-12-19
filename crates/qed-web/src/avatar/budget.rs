//! The limits on fetching pictures from GitHub. Every read of an unclaimed owner's page may ask
//! for a fetch, and a crawler reads many: without a limit, a crawl would spend the GitHub App's
//! rate limit, which sign-in and claims need, and queue downloads without end. So the process
//! fetches at most [`PER_HOUR`] pictures an hour, at most [`BURST`] at once after a quiet spell,
//! and runs at most [`IN_FLIGHT`] fetches at a time. A fetch over a limit is skipped, counted,
//! and tried again by a later page read.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Pictures fetched from GitHub per hour, across the process.
pub const PER_HOUR: f64 = 300.0;
/// Fetches the budget allows at once after a quiet spell.
pub const BURST: f64 = 30.0;
/// Fetches under way at once, each from its GitHub calls to its stored picture.
pub const IN_FLIGHT: usize = 4;

/// A token bucket: `capacity` tokens, refilled at `per_sec`.
#[derive(Debug)]
struct Bucket {
    capacity: f64,
    per_sec: f64,
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn new(capacity: f64, per_hour: f64, now: Instant) -> Bucket {
        Bucket {
            capacity,
            per_sec: per_hour / 3600.0,
            tokens: capacity,
            at: now,
        }
    }

    /// Take one token at `now`, if there is one.
    fn take(&mut self, now: Instant) -> bool {
        let gained = now.saturating_duration_since(self.at).as_secs_f64() * self.per_sec;
        self.tokens = (self.tokens + gained).min(self.capacity);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// The process's budget for picture fetches from GitHub.
pub struct FetchBudget {
    bucket: Mutex<Bucket>,
    in_flight: std::sync::Arc<Semaphore>,
    /// Fetches skipped because [`IN_FLIGHT`] were under way.
    busy: AtomicU64,
    /// Fetches skipped because the hour's budget was spent.
    spent: AtomicU64,
}

impl Default for FetchBudget {
    fn default() -> FetchBudget {
        FetchBudget {
            bucket: Mutex::new(Bucket::new(BURST, PER_HOUR, Instant::now())),
            in_flight: std::sync::Arc::new(Semaphore::new(IN_FLIGHT)),
            busy: AtomicU64::new(0),
            spent: AtomicU64::new(0),
        }
    }
}

impl FetchBudget {
    /// A turn to run a fetch, or `None` when [`IN_FLIGHT`] are under way. The turn ends when the
    /// permit is dropped.
    pub fn start(&self) -> Option<OwnedSemaphorePermit> {
        let turn = self.in_flight.clone().try_acquire_owned().ok();
        if turn.is_none() {
            self.busy.fetch_add(1, Ordering::Relaxed);
        }
        turn
    }

    /// Whether the budget allows one more call to GitHub now.
    pub fn take(&self) -> bool {
        let ok = self
            .bucket
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take(Instant::now());
        if !ok {
            self.spent.fetch_add(1, Ordering::Relaxed);
        }
        ok
    }

    /// The skipped fetches, in the Prometheus text format.
    pub fn render(&self, out: &mut String) {
        out.push_str(&format!(
            "# HELP qed_avatar_fetches_skipped_total Picture fetches from GitHub skipped by a limit.\n# TYPE qed_avatar_fetches_skipped_total counter\nqed_avatar_fetches_skipped_total{{reason=\"busy\"}} {}\nqed_avatar_fetches_skipped_total{{reason=\"budget\"}} {}\n",
            self.busy.load(Ordering::Relaxed),
            self.spent.load(Ordering::Relaxed),
        ));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_budget_allows_a_burst_then_refills_at_its_rate() {
        let t0 = Instant::now();
        let mut b = Bucket::new(3.0, 360.0, t0);
        assert!((0..3).all(|_| b.take(t0)), "the burst");
        assert!(!b.take(t0), "spent");
        // 360 an hour is one every ten seconds.
        assert!(!b.take(t0 + Duration::from_secs(9)));
        assert!(b.take(t0 + Duration::from_secs(10)));
        assert!(!b.take(t0 + Duration::from_secs(10)));
        // A long quiet spell refills no more than the burst.
        let later = t0 + Duration::from_secs(36_000);
        assert_eq!((0..10).filter(|_| b.take(later)).count(), 3);
    }

    #[test]
    fn a_crawl_spends_at_most_the_burst_and_the_rate() {
        let t0 = Instant::now();
        let mut b = Bucket::new(BURST, PER_HOUR, t0);
        // 100,000 owner pages read within one hour.
        let allowed = (0..100_000u64)
            .filter(|i| b.take(t0 + Duration::from_millis(i * 36)))
            .count();
        assert!(
            allowed as f64 <= BURST + PER_HOUR,
            "{allowed} fetches in an hour"
        );
    }

    #[test]
    fn at_most_a_few_fetches_run_at_once() {
        let budget = FetchBudget::default();
        let turns: Vec<_> = (0..IN_FLIGHT).filter_map(|_| budget.start()).collect();
        assert_eq!(turns.len(), IN_FLIGHT);
        assert!(budget.start().is_none());
        drop(turns);
        assert!(budget.start().is_some());
        let mut text = String::new();
        budget.render(&mut text);
        assert!(text.contains("qed_avatar_fetches_skipped_total{reason=\"busy\"} 1"));
    }
}
