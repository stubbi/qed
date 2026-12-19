//! The interactive lane (ADR 0055, decision 1; docs/verification.md, "The interactive lane").
//!
//! With `QED_INTERACTIVE_RUNS` above zero, the worker runs one more job loop that takes only
//! interactive verify jobs, the checks a person waits for at the screen: course checks and drafts
//! sent from the workspace, the API or MCP (`qed_core::db::jobs::INTERACTIVE_PRIORITY`). It has
//! room of its own, the first `runs` of the runs the quotas leave, and the batch loops lease what
//! is left after it ([`split`]). One listener per worker hears each new check (`LISTEN` on
//! `jobs::INTERACTIVE_CHANNEL`) and wakes the loop; the loop also looks every 2 s, so a lost
//! notification or a lost connection delays a check by 2 s at most.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use prometheus::{Histogram, HistogramOpts, IntCounter, IntGauge};
use qed_core::db::jobs;
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::{Notify, watch};

use crate::room::Lease;

/// The most interactive runs at once a setting may ask for: each holds a run's room.
const MOST_RUNS: u32 = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// Interactive runs at once, across workers (`QED_INTERACTIVE_RUNS`). Zero, the default, keeps
    /// the lane off: interactive jobs then go first in the batch loops, with batch work's turn.
    pub runs: u32,
    /// The memory a step of a small source run requests, by environment
    /// (`QED_STEP_MEMORY_BY_ENVIRONMENT`, `crate::step_memory`).
    pub step_memory: crate::step_memory::Table,
}

impl Settings {
    pub fn from_vars(var: &impl Fn(&str) -> Option<String>) -> anyhow::Result<Settings> {
        let runs = match var("QED_INTERACTIVE_RUNS") {
            None => 0,
            Some(v) => v
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| *n <= MOST_RUNS)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "QED_INTERACTIVE_RUNS is {v:?}: give a whole number from 0 to {MOST_RUNS}"
                    )
                })?,
        };
        let step_memory =
            crate::step_memory::Table::parse(var("QED_STEP_MEMORY_BY_ENVIRONMENT").as_deref())?;
        Ok(Settings { runs, step_memory })
    }

    pub fn on(&self) -> bool {
        self.runs > 0
    }
}

/// What the batch loops and the lane may lease of `lease`, the verify runs the quotas leave after
/// the library replay: the lane the first `runs` of it, batch work the rest. With no limit read,
/// batch work has none and the lane its own `runs`; before the first reading, neither leases.
pub fn split(lease: Lease, runs: u32) -> (Option<i64>, Option<i64>) {
    let runs = i64::from(runs);
    match lease.budget() {
        Some(room) => {
            let lane = room.min(runs);
            (Some(room - lane), Some(lane))
        }
        None => (None, Some(runs)),
    }
}

static CLAIM_WAIT: LazyLock<Histogram> = LazyLock::new(|| {
    let h = Histogram::with_opts(
        HistogramOpts::new(
            "qed_interactive_claim_wait_seconds",
            "How long an interactive verify job was ready before the lane claimed it",
        )
        .buckets(vec![
            0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 15.0, 60.0, 300.0, 1800.0,
        ]),
    )
    .expect("valid metric");
    let _ = crate::metrics::REGISTRY.register(Box::new(h.clone()));
    h
});

static NOTIFICATIONS: LazyLock<IntCounter> = LazyLock::new(|| {
    let c = IntCounter::new(
        "qed_interactive_notifications_total",
        "Notifications of a queued interactive verify job the worker's listener received",
    )
    .expect("valid metric");
    let _ = crate::metrics::REGISTRY.register(Box::new(c.clone()));
    c
});

static LISTENING: LazyLock<IntGauge> = LazyLock::new(|| {
    let g = IntGauge::new(
        "qed_interactive_listening",
        "1 while the worker listens for new interactive verify jobs, 0 while it only polls",
    )
    .expect("valid metric");
    let _ = crate::metrics::REGISTRY.register(Box::new(g.clone()));
    g
});

/// The lane claimed a job that was ready for `waited_ms`.
pub fn claimed(waited_ms: i64) {
    CLAIM_WAIT.observe(waited_ms.max(0) as f64 / 1000.0);
}

/// Register the lane's metrics, so that they show before the first check.
pub fn describe_metrics() {
    LazyLock::force(&CLAIM_WAIT);
    LazyLock::force(&NOTIFICATIONS);
    LISTENING.set(0);
}

/// Listen on `jobs::INTERACTIVE_CHANNEL` until `stop`, and wake the lane's loop for each
/// notification. One connection of `pool` is held for it: one per worker, whatever the number of
/// checks. After a (re)connection the loop is woken once too, since notifications sent while no
/// connection listened are lost. A failure to connect is retried after 1 s, doubling to 30 s;
/// meanwhile the loop's poll every 2 s claims the checks.
pub async fn listen(pool: PgPool, wake: Arc<Notify>, mut stop: watch::Receiver<bool>) {
    let mut backoff = Duration::from_secs(1);
    while !*stop.borrow() {
        let connect = async {
            let mut l = PgListener::connect_with(&pool).await?;
            l.listen(jobs::INTERACTIVE_CHANNEL).await?;
            anyhow::Ok(l)
        };
        let mut listener = tokio::select! {
            _ = stop.changed() => return,
            l = connect => match l {
                Ok(l) => l,
                Err(error) => {
                    tracing::warn!(error = %format!("{error:#}"), retry_secs = backoff.as_secs(),
                        "listening for interactive jobs failed; the lane polls meanwhile");
                    tokio::select! {
                        _ = stop.changed() => return,
                        _ = tokio::time::sleep(backoff) => {}
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                    continue;
                }
            },
        };
        backoff = Duration::from_secs(1);
        LISTENING.set(1);
        wake.notify_one();
        loop {
            tokio::select! {
                _ = stop.changed() => {
                    LISTENING.set(0);
                    return;
                }
                next = listener.try_recv() => match next {
                    Ok(Some(_)) => {
                        NOTIFICATIONS.inc();
                        wake.notify_one();
                    }
                    // The connection was lost and made again: look once.
                    Ok(None) => wake.notify_one(),
                    Err(error) => {
                        tracing::warn!(error = %format!("{error:#}"),
                            "the interactive listener stopped; connecting again");
                        break;
                    }
                },
            }
        }
        LISTENING.set(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(vars: &[(&str, &str)]) -> anyhow::Result<Settings> {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Settings::from_vars(&|name: &str| {
            vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        })
    }

    #[test]
    fn the_lane_is_off_until_it_has_runs() {
        assert!(!settings(&[]).unwrap().on());
        assert!(!settings(&[("QED_INTERACTIVE_RUNS", "0")]).unwrap().on());
        assert_eq!(settings(&[("QED_INTERACTIVE_RUNS", "2")]).unwrap().runs, 2);
        for bad in ["-1", "two", "33", ""] {
            assert!(
                settings(&[("QED_INTERACTIVE_RUNS", bad)]).is_err(),
                "{bad:?}"
            );
        }
    }

    /// Production on 19 Dec 2026: the quotas leave three runs, the library replay keeps one.
    #[test]
    fn the_lane_leases_first_and_batch_work_what_is_left() {
        assert_eq!(split(Lease::Within(2), 0), (Some(2), Some(0)));
        assert_eq!(split(Lease::Within(2), 1), (Some(1), Some(1)));
        assert_eq!(split(Lease::Within(2), 2), (Some(0), Some(2)));
        assert_eq!(split(Lease::Within(1), 2), (Some(0), Some(1)));
        assert_eq!(split(Lease::Within(5), 2), (Some(3), Some(2)));
        assert_eq!(split(Lease::Unread, 2), (Some(0), Some(0)));
        assert_eq!(split(Lease::Any, 2), (None, Some(2)));
    }
}
