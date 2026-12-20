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

/// How the listener tells a dead connection from a quiet one. A connection that died without a
/// word (a dropped NAT entry, a lost host) leaves `try_recv` waiting for good. So after `every`
/// without a notification the listener asks its connection `select 1`, and one that does not
/// answer within `within` is dropped and made again; meanwhile `qed_interactive_listening` is 0.
#[derive(Debug, Clone, Copy)]
pub struct Health {
    pub every: Duration,
    pub within: Duration,
}

/// Production's: a dead connection shows within 35 s.
pub const HEALTH: Health = Health {
    every: Duration::from_secs(30),
    within: Duration::from_secs(5),
};

/// Listen on `jobs::INTERACTIVE_CHANNEL` until `stop`, and wake each of the loops in `wake` for
/// each notification. One connection of `pool` is held for it: one per worker, whatever the number
/// of checks. After a (re)connection the loops are woken once too, since notifications sent while
/// no connection listened are lost. A failure to connect is retried after 1 s, doubling to 30 s;
/// meanwhile the loops' poll every 2 s claims the checks. The connection is checked as [`HEALTH`]
/// says.
pub async fn listen(pool: PgPool, wake: Vec<Arc<Notify>>, stop: watch::Receiver<bool>) {
    listen_with(pool, wake, stop, HEALTH, &LISTENING).await
}

/// [`listen`], checking the connection as `health` says and showing whether it listens on
/// `listening`.
pub async fn listen_with(
    pool: PgPool,
    wake: Vec<Arc<Notify>>,
    stop: watch::Receiver<bool>,
    health: Health,
    listening: &IntGauge,
) {
    listen_on(
        pool,
        jobs::INTERACTIVE_CHANNEL,
        wake,
        stop,
        health,
        listening,
    )
    .await
}

/// [`listen_with`] on `channel`: the check loop of submitted exports listens on its own
/// (`crate::check_run::JOB_CHANNEL`).
pub async fn listen_on(
    pool: PgPool,
    channel: &str,
    wake: Vec<Arc<Notify>>,
    mut stop: watch::Receiver<bool>,
    health: Health,
    listening: &IntGauge,
) {
    let wake_all = || wake.iter().for_each(|w| w.notify_one());
    let mut backoff = Duration::from_secs(1);
    while !*stop.borrow() {
        let connect = async {
            let mut l = PgListener::connect_with(&pool).await?;
            l.listen(channel).await?;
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
        listening.set(1);
        wake_all();
        loop {
            // `try_recv` keeps what it read of a message when a branch beside it ends first.
            tokio::select! {
                _ = stop.changed() => {
                    listening.set(0);
                    return;
                }
                next = tokio::time::timeout(health.every, listener.try_recv()) => match next {
                    Ok(Ok(Some(_))) => {
                        NOTIFICATIONS.inc();
                        wake_all();
                    }
                    // The connection was lost and made again: look once.
                    Ok(Ok(None)) => wake_all(),
                    Ok(Err(error)) => {
                        tracing::warn!(error = %format!("{error:#}"),
                            "the interactive listener stopped; connecting again");
                        break;
                    }
                    Err(_quiet) => {
                        let answered = tokio::time::timeout(
                            health.within,
                            sqlx::query("select 1").execute(&mut listener),
                        )
                        .await;
                        if !matches!(answered, Ok(Ok(_))) {
                            tracing::warn!(within_secs = health.within.as_secs(),
                                "the interactive listener's connection did not answer; connecting again");
                            break;
                        }
                    }
                },
            }
        }
        listening.set(0);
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

    /// A TCP proxy to Postgres, as the network between a worker and its database: `freeze` holds
    /// every connection made so far open and passes nothing more, as a connection whose peer is
    /// gone without a word; while `refuse` is set, new connections are closed at once.
    struct Proxy {
        addr: std::net::SocketAddr,
        accepted: Arc<std::sync::atomic::AtomicUsize>,
        frozen: watch::Sender<usize>,
        refuse: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Proxy {
        async fn to(server: String) -> Proxy {
            use std::sync::atomic::Ordering;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let refuse = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (frozen, _) = watch::channel(0usize);
            let (counted, refused, freezes) = (accepted.clone(), refuse.clone(), frozen.clone());
            tokio::spawn(async move {
                while let Ok((client, _)) = listener.accept().await {
                    if refused.load(Ordering::SeqCst) {
                        continue;
                    }
                    let n = counted.fetch_add(1, Ordering::SeqCst) + 1;
                    let Ok(db) = tokio::net::TcpStream::connect(&server).await else {
                        continue;
                    };
                    let (client_read, client_write) = client.into_split();
                    let (db_read, db_write) = db.into_split();
                    tokio::spawn(pipe(client_read, db_write, freezes.subscribe(), n));
                    tokio::spawn(pipe(db_read, client_write, freezes.subscribe(), n));
                }
            });
            Proxy {
                addr,
                accepted,
                frozen,
                refuse,
            }
        }

        fn accepted(&self) -> usize {
            self.accepted.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn freeze(&self) {
            self.refuse.store(true, std::sync::atomic::Ordering::SeqCst);
            self.frozen.send_replace(self.accepted());
        }

        fn heal(&self) {
            self.refuse
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Copy `from` to `to` until connection `n` is frozen; then hold both and pass nothing.
    async fn pipe(
        mut from: tokio::net::tcp::OwnedReadHalf,
        mut to: tokio::net::tcp::OwnedWriteHalf,
        mut frozen: watch::Receiver<usize>,
        n: usize,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut buf = vec![0u8; 16 << 10];
        loop {
            let freeze = async { frozen.wait_for(|upto| *upto >= n).await.is_ok() };
            tokio::select! {
                _ = freeze => break,
                read = from.read(&mut buf) => match read {
                    Ok(0) | Err(_) => return,
                    Ok(k) => {
                        if to.write_all(&buf[..k]).await.is_err() {
                            return;
                        }
                    }
                },
            }
        }
        let _held = (from, to);
        std::future::pending::<()>().await
    }

    async fn until(within: Duration, what: impl Fn() -> bool) -> Option<Duration> {
        let started = std::time::Instant::now();
        while started.elapsed() < within {
            if what() {
                return Some(started.elapsed());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        None
    }

    /// A connection that answers keeps listening through its health checks. One that stops
    /// answering without a word shows as not listening within `every` and `within`, and the
    /// listener connects again once the database can be reached, and wakes the loops.
    #[tokio::test]
    async fn a_connection_that_stops_answering_shows_and_is_made_again() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
        let proxy = Proxy::to(format!("{}:{}", options.get_host(), options.get_port())).await;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(3)
            .acquire_timeout(Duration::from_secs(2))
            .connect_lazy_with(
                options
                    .host(&proxy.addr.ip().to_string())
                    .port(proxy.addr.port()),
            );
        let listening = IntGauge::new("test_interactive_listening", "test").unwrap();
        let wake = Arc::new(Notify::new());
        let (stop, stopped) = watch::channel(false);
        let health = Health {
            every: Duration::from_millis(300),
            within: Duration::from_millis(300),
        };
        let task = tokio::spawn({
            let (listening, wake) = (listening.clone(), wake.clone());
            async move { listen_with(pool, vec![wake], stopped, health, &listening).await }
        });
        until(Duration::from_secs(10), || listening.get() == 1)
            .await
            .expect("the listener connects");
        tokio::time::timeout(Duration::from_secs(1), wake.notified())
            .await
            .expect("a connection wakes the loops");
        // Four health checks of a connection that answers change nothing.
        tokio::time::sleep(Duration::from_millis(1300)).await;
        assert_eq!((listening.get(), proxy.accepted()), (1, 1));

        proxy.freeze();
        let shown = until(Duration::from_secs(5), || listening.get() == 0)
            .await
            .expect("a dead connection shows as not listening");
        eprintln!("a connection that stopped answering showed after {shown:?}");
        assert!(shown < Duration::from_secs(2), "{shown:?}");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(listening.get(), 0, "no connection can be made");

        proxy.heal();
        let back = until(Duration::from_secs(10), || listening.get() == 1)
            .await
            .expect("the listener connects again");
        eprintln!("the listener connected again {back:?} after the database could be reached");
        tokio::time::timeout(Duration::from_secs(1), wake.notified())
            .await
            .expect("connecting again wakes the loops");
        stop.send(true).unwrap();
        task.await.unwrap();
        assert_eq!(listening.get(), 0);
    }
}
