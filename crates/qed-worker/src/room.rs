//! Room in the cluster for runs (docs/verification.md, "Waiting for room").
//!
//! Each run holds one volume, and the quota of `qed-verify` holds a fixed number of them. The
//! worker leases a verify job only while the quota has a volume free for its run, counting the
//! volumes that ended runs left behind. When the cluster refuses a run's volume, Job or pod anyway,
//! or no node takes a step's pod in time, the run is not judged: its job goes back to the queue
//! after a backoff without using an attempt (`qed_core::db::jobs::wait_for_room`).

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use qed_verify::local::{Command, Outcome};
use qed_verify::pipeline::Executor;
use tokio::sync::mpsc::Sender;

use crate::kube::{Labelled, Quota};

/// The cluster had no room for a run: a quota refused its volume, a step's Job or a step's pod,
/// or no node took a step's pod in time. Nothing about the run's inputs is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoRoom(pub String);

impl std::fmt::Display for NoRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoRoom {}

/// The refusal in `e`'s chain, when the cluster had no room.
pub fn no_room(e: &anyhow::Error) -> Option<&NoRoom> {
    e.chain().find_map(|c| c.downcast_ref::<NoRoom>())
}

/// An executor that remembers the first step the cluster had no room for. The pipeline records
/// that step as a fault and decides nothing after it; the worker reads [`Watched::refused`] and
/// puts the job back instead of recording the run. Steps asked for after a refusal are refused
/// too, so the run leaves nothing new in the cluster.
pub struct Watched<'a> {
    inner: &'a dyn Executor,
    refused: Mutex<Option<String>>,
    placed: AtomicBool,
}

impl<'a> Watched<'a> {
    pub fn new(inner: &'a dyn Executor) -> Watched<'a> {
        Watched {
            inner,
            refused: Mutex::new(None),
            placed: AtomicBool::new(false),
        }
    }

    /// What the cluster refused, when it had no room for a step of this run.
    pub fn refused(&self) -> Option<String> {
        self.refused
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Whether a step of this run had room and ran.
    pub fn placed(&self) -> bool {
        self.placed.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Executor for Watched<'_> {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        if let Some(why) = self.refused() {
            return Err(NoRoom(why).into());
        }
        let result = self.inner.run(cmd, log).await;
        match &result {
            Ok(_) => self.placed.store(true, Ordering::SeqCst),
            Err(e) => {
                if let Some(NoRoom(why)) = no_room(e) {
                    self.refused
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_or_insert_with(|| why.clone());
                }
            }
        }
        result
    }

    async fn finish(&self, work: &Path) {
        self.inner.finish(work).await
    }

    fn sandbox(&self) -> String {
        self.inner.sandbox()
    }

    fn image(&self) -> String {
        self.inner.image()
    }

    fn host(&self) -> String {
        self.inner.host()
    }
}

/// What the claim quota leaves for runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    /// The most claims the quota allows.
    pub limit: u32,
    /// Claims the quota counts that no running run holds: volumes of runs that ended, until the
    /// reaper has removed them, and any other claim in the namespace.
    pub left_behind: u32,
}

impl Room {
    /// How many verify jobs may run at once, across all workers: one volume each.
    pub fn runs(&self) -> u32 {
        self.limit.saturating_sub(self.left_behind)
    }
}

/// The room the quota leaves, from the quota, the run volumes `listed`, and the runs `running`.
/// A volume whose run is running is that run's; every other claim the quota counts is left
/// behind. Reads that race with a run's start or end count a volume as left behind for one
/// measurement, never the other way round.
pub fn room(quota: Quota, listed: &[Labelled], running: &HashSet<String>) -> Room {
    let held = listed
        .iter()
        .filter(|l| !l.job && running.contains(&l.run))
        .count();
    let held = u32::try_from(held).unwrap_or(u32::MAX);
    Room {
        limit: quota.hard,
        left_behind: quota.used.saturating_sub(held),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    /// Answers each step with the next result of `script` and counts the steps it was asked for.
    struct Scripted {
        script: Mutex<Vec<anyhow::Result<Outcome>>>,
        asked: AtomicUsize,
    }

    #[async_trait]
    impl Executor for Scripted {
        async fn run(&self, _cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            self.script.lock().unwrap().remove(0)
        }
        fn sandbox(&self) -> String {
            "scripted".into()
        }
        fn image(&self) -> String {
            "image".into()
        }
        fn host(&self) -> String {
            "host".into()
        }
    }

    fn scripted(script: Vec<anyhow::Result<Outcome>>) -> Scripted {
        Scripted {
            script: Mutex::new(script),
            asked: AtomicUsize::new(0),
        }
    }

    fn cmd() -> Command {
        Command {
            argv: vec!["true".into()],
            cwd: "/".into(),
            timeout: Duration::from_secs(1),
            ..Default::default()
        }
    }

    async fn step(e: &dyn Executor) -> anyhow::Result<Outcome> {
        let (log, _) = tokio::sync::mpsc::channel(1);
        e.run(cmd(), log).await
    }

    /// The worker puts a job back only when the cluster said it had no room, and a run stops
    /// asking the cluster for anything once it did.
    #[tokio::test]
    async fn a_refusal_for_room_is_remembered_and_ends_the_run() {
        let quota = "the cluster refused the run's volume: exceeded quota: qed-verify";
        let inner = scripted(vec![
            Ok(Outcome::default()),
            Err(anyhow::Error::new(NoRoom(quota.into())).context("collect")),
            Ok(Outcome::default()),
        ]);
        let watched = Watched::new(&inner);
        step(&watched).await.unwrap();
        assert!(watched.placed());
        assert_eq!(watched.refused(), None);
        let e = step(&watched).await.unwrap_err();
        assert_eq!(no_room(&e), Some(&NoRoom(quota.into())));
        assert_eq!(watched.refused().as_deref(), Some(quota));
        let e = step(&watched).await.unwrap_err();
        assert!(no_room(&e).is_some());
        assert_eq!(
            inner.asked.load(Ordering::SeqCst),
            2,
            "nothing is asked after"
        );

        // Any other error is the step's fault, as before.
        let inner = scripted(vec![Err(anyhow::anyhow!("the API server is gone"))]);
        let watched = Watched::new(&inner);
        assert!(no_room(&step(&watched).await.unwrap_err()).is_none());
        assert_eq!((watched.refused(), watched.placed()), (None, false));
    }

    fn volume(run: &str) -> Labelled {
        Labelled {
            job: false,
            name: format!("qed-run-{run}"),
            run: run.into(),
        }
    }

    /// 7 Dec 2026: volumes of runs that had ended held the quota. They are left behind, and the
    /// room for new runs is what they leave.
    #[test]
    fn volumes_no_running_run_holds_take_room() {
        let running: HashSet<String> = ["a", "b"].map(String::from).into();
        let mut listed = vec![volume("a"), volume("b"), volume("ended")];
        listed.push(Labelled {
            job: true,
            name: "qed-a-0001-step".into(),
            run: "a".into(),
        });
        let r = room(Quota { hard: 8, used: 3 }, &listed, &running);
        assert_eq!((r.limit, r.left_behind, r.runs()), (8, 1, 7));

        // A claim the quota counts but no run label names (another tool's) takes room too.
        let r = room(Quota { hard: 8, used: 4 }, &listed, &running);
        assert_eq!(r.runs(), 6);

        // Seven stuck volumes, as at 14:01: one place for a run.
        let stuck: Vec<Labelled> = (0..7).map(|i| volume(&format!("old{i}"))).collect();
        let r = room(Quota { hard: 8, used: 7 }, &stuck, &running);
        assert_eq!(r.runs(), 1);
        let r = room(Quota { hard: 8, used: 9 }, &stuck, &HashSet::new());
        assert_eq!(r.runs(), 0);
    }
}
