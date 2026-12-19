//! Checks a person waits for (ADR 0055, decision 1; docs/verification.md, "Interactive checks").
//!
//! The job loops claim interactive verify jobs by the rules of #319: the band at
//! `jobs::INTERACTIVE_PRIORITY` first, each sender's share, the overflow band and batch work's
//! turn. Two things are added. One listener per worker hears each new interactive job (`LISTEN`
//! on `jobs::INTERACTIVE_CHANNEL`) and wakes the loops that claim verify jobs, so that a free slot
//! takes a check at once; the loops still look every 2 s, so a lost notification or a lost
//! connection delays a check by 2 s at most. And room may be held for checks
//! (`QED_INTERACTIVE_RESERVED_RUNS`, zero by default): batch verify work then leases only the
//! rest of the room ([`split`]), while checks may still take any free run.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use prometheus::{IntCounter, IntGauge};
use qed_core::db::jobs;
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::{Notify, watch};

use crate::room::Lease;

/// The most runs a setting may hold for checks.
const MOST_RUNS: u32 = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// Runs held for checks, across workers (`QED_INTERACTIVE_RESERVED_RUNS`). Zero, the default,
    /// holds none: checks then borrow the slots batch work leaves, as #319 decided. A held run
    /// stays empty while no check waits, and so costs batch work a run.
    pub reserved: u32,
    /// The memory a step of a small source run requests, by environment and role
    /// (`QED_STEP_MEMORY_BY_ENVIRONMENT`, `crate::step_memory`).
    pub step_memory: crate::step_memory::Table,
}

impl Settings {
    pub fn from_vars(var: &impl Fn(&str) -> Option<String>) -> anyhow::Result<Settings> {
        let reserved = match var("QED_INTERACTIVE_RESERVED_RUNS") {
            None => 0,
            Some(v) => v
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| *n <= MOST_RUNS)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "QED_INTERACTIVE_RESERVED_RUNS is {v:?}: give a whole number from 0 to {MOST_RUNS}"
                    )
                })?,
        };
        let step_memory =
            crate::step_memory::Table::parse(var("QED_STEP_MEMORY_BY_ENVIRONMENT").as_deref())?;
        Ok(Settings {
            reserved,
            step_memory,
        })
    }
}

/// The verify budget of a claim and the part of it held for checks, from `lease`, the verify runs
/// the quotas leave after the library replay. Checks may take the whole budget; batch verify work
/// its budget less the held part. With no limit read nothing is held, since there is no room to
/// hold it in; before the first reading, nothing is leased.
pub fn split(lease: Lease, reserved: u32) -> (Option<i64>, i64) {
    match lease.budget() {
        Some(room) => (Some(room), room.min(i64::from(reserved))),
        None => (None, 0),
    }
}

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

/// Register the listener's metrics, so that they show before the first check.
pub fn describe_metrics() {
    LazyLock::force(&NOTIFICATIONS);
    LISTENING.set(0);
}

/// Listen on `jobs::INTERACTIVE_CHANNEL` until `stop`, and wake each of the loops in `wake` for
/// each notification. One connection of `pool` is held for it: one per worker, whatever the number
/// of checks. After a (re)connection the loops are woken once too, since notifications sent while
/// no connection listened are lost. A failure to connect is retried after 1 s, doubling to 30 s;
/// meanwhile the loops' poll every 2 s claims the checks.
pub async fn listen(pool: PgPool, wake: Vec<Arc<Notify>>, mut stop: watch::Receiver<bool>) {
    let wake_all = || wake.iter().for_each(|w| w.notify_one());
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
                        "listening for interactive jobs failed; the job loops poll meanwhile");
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
        wake_all();
        loop {
            tokio::select! {
                _ = stop.changed() => {
                    LISTENING.set(0);
                    return;
                }
                next = listener.try_recv() => match next {
                    Ok(Some(_)) => {
                        NOTIFICATIONS.inc();
                        wake_all();
                    }
                    // The connection was lost and made again: look once.
                    Ok(None) => wake_all(),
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
    fn no_room_is_held_for_checks_unless_set() {
        assert_eq!(settings(&[]).unwrap().reserved, 0);
        assert_eq!(
            settings(&[("QED_INTERACTIVE_RESERVED_RUNS", "2")])
                .unwrap()
                .reserved,
            2
        );
        for bad in ["-1", "two", "33", ""] {
            assert!(
                settings(&[("QED_INTERACTIVE_RESERVED_RUNS", bad)]).is_err(),
                "{bad:?}"
            );
        }
    }

    /// Production on 19 Dec 2026: the quotas leave three runs, the library replay keeps one.
    #[test]
    fn checks_may_take_the_room_and_batch_work_all_but_the_held_part() {
        assert_eq!(split(Lease::Within(2), 0), (Some(2), 0));
        assert_eq!(split(Lease::Within(2), 1), (Some(2), 1));
        assert_eq!(split(Lease::Within(2), 3), (Some(2), 2));
        assert_eq!(split(Lease::Within(5), 2), (Some(5), 2));
        assert_eq!(split(Lease::Unread, 2), (Some(0), 0));
        assert_eq!(split(Lease::Any, 2), (None, 0));
    }
}
