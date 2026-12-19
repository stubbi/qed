//! Room in the cluster for runs (docs/verification.md, "Waiting for room").
//!
//! Each run holds one volume and its configured share of pods, memory and CPU. The quotas of
//! `qed-verify` limit those resources. The worker leases a verify job only while every quota
//! has room for one more run, counting what ended runs and other pods hold. When the cluster
//! refuses a run's volume, Job or pod anyway, or no node takes a step's pod in time, the run is not
//! judged: its job goes back to the queue after a backoff without using an attempt
//! (`qed_core::db::jobs::wait_for_room`).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qed_verify::local::{Command, Outcome};
use qed_verify::pipeline::Executor;
use tokio::sync::mpsc::Sender;

use crate::kube::{Labelled, Quota, RunPod};

/// The cluster had no room for a run: a quota refused its volume, a step's Job or a step's pod,
/// or no node took a step's pod in time. Nothing about the run's inputs is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoRoom {
    pub why: String,
    /// Time spent waiting for the refused operation, excluding successful work and cleanup.
    pub waited: Duration,
    /// The memory a refused step asked for, in bytes, where that is more than the step memory: a
    /// library replay root's step at its attempt's memory, or a step that ran out of the step
    /// memory and asked for more to run again (`Command::retry_memory`). A library replay root
    /// counts such a refusal as an interruption (ADR 0048).
    pub retry_memory: Option<u64>,
    /// No node had the memory the pod asks for: the scheduler said `Insufficient memory`. Only
    /// such a refusal may carry `retry_memory`. A quota's refusal, which a run that ends frees, and
    /// a node's want of CPU, pods or volumes, are waits for room however much the step asked for.
    pub no_node: bool,
}

impl NoRoom {
    pub fn new(why: impl Into<String>, waited: Duration) -> Self {
        Self {
            why: why.into(),
            waited,
            retry_memory: None,
            no_node: false,
        }
    }

    /// No node had the memory the pod asks for.
    pub fn for_no_node(why: impl Into<String>, waited: Duration) -> Self {
        Self {
            no_node: true,
            ..Self::new(why, waited)
        }
    }
}

impl std::fmt::Display for NoRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for NoRoom {}

/// The refusal in `e`'s chain, when the cluster had no room.
pub fn no_room(e: &anyhow::Error) -> Option<&NoRoom> {
    e.chain().find_map(|c| c.downcast_ref::<NoRoom>())
}

/// An executor that remembers the first step the cluster had no room for. The pipeline records
/// that step as a fault; the worker reads [`Watched::refused`] and puts the job back instead of
/// recording the run. Steps asked for after a refusal are refused too. Steps already admitted
/// to the executor finish before the run is abandoned.
pub struct Watched<'a> {
    inner: &'a dyn Executor,
    refused: Mutex<Option<NoRoom>>,
}

impl<'a> Watched<'a> {
    pub fn new(inner: &'a dyn Executor) -> Watched<'a> {
        Watched {
            inner,
            refused: Mutex::new(None),
        }
    }

    /// What the cluster refused, when it had no room for a step of this run.
    pub fn refused(&self) -> Option<NoRoom> {
        self.refused
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn remember(&self, result: &anyhow::Result<Outcome>) {
        if let Err(e) = result
            && let Some(refusal) = no_room(e)
        {
            self.refused
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_with(|| refusal.clone());
        }
    }
}

#[async_trait]
impl Executor for Watched<'_> {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        if let Some(r) = self.refused() {
            return Err(r.into());
        }
        let result = self.inner.run(cmd, log).await;
        self.remember(&result);
        result
    }

    async fn run_batch(
        &self,
        batch: Vec<qed_verify::group::BatchCommand>,
    ) -> Vec<anyhow::Result<Outcome>> {
        if let Some(r) = self.refused() {
            return batch.iter().map(|_| Err(r.clone().into())).collect();
        }
        let outcomes = self.inner.run_batch(batch).await;
        for o in &outcomes {
            self.remember(o);
        }
        outcomes
    }

    fn batches_share_a_sandbox(&self) -> bool {
        self.inner.batches_share_a_sandbox()
    }

    fn batch_sandbox(&self) -> String {
        self.inner.batch_sandbox()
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

    fn steps_at_once(&self) -> usize {
        self.inner.steps_at_once()
    }

    fn minimum_step_timeout(&self) -> std::time::Duration {
        self.inner.minimum_step_timeout()
    }
}

/// What the quotas leave for runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    /// How many verify jobs may run at once, across all workers: the least of `by_resource`.
    pub runs: u32,
    /// Each quota resource a run needs, with the quota that leaves the least room for it.
    pub by_resource: BTreeMap<String, ResourceRoom>,
}

/// What one quota resource leaves for runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceRoom {
    /// What the quota allows.
    pub hard: i64,
    /// What the quota counts that no running run holds: the volumes and pods of runs that ended,
    /// until they are gone, and anything else in the namespace.
    pub left_behind: i64,
    /// What one run needs.
    pub need: i64,
    pub runs: u32,
}

/// The room the `quotas` leave for runs that each `need` so much, given the run volumes `listed`,
/// the run pods `pods`, and the runs `running`. What a running run's volume and pods hold is that
/// run's; everything else the quota counts is left behind. Reads that race with a run's start or
/// end count something as left behind for one measurement, never the other way round. `None` when
/// no quota limits anything a run needs.
pub fn room(
    quotas: &[Quota],
    need: &BTreeMap<String, i64>,
    listed: &[Labelled],
    pods: &[RunPod],
    running: &HashSet<String>,
) -> Option<Room> {
    let held = |key: &str| -> i64 {
        let claims = listed
            .iter()
            .filter(|l| !l.job && running.contains(&l.run))
            .count() as i64;
        let pods: i64 = pods
            .iter()
            .filter(|p| running.contains(&p.run))
            .filter_map(|p| p.counts.get(key))
            .sum();
        match key {
            "persistentvolumeclaims" | "count/persistentvolumeclaims" => claims,
            _ => pods,
        }
    };
    let mut by_resource: BTreeMap<String, ResourceRoom> = BTreeMap::new();
    for quota in quotas {
        for (key, &hard) in &quota.hard {
            let Some(&need) = need.get(key).filter(|n| **n > 0) else {
                continue;
            };
            let used = quota.used.get(key).copied().unwrap_or(0);
            let left_behind = (used - held(key)).max(0);
            let runs = u32::try_from((hard - left_behind).max(0) / need).unwrap_or(u32::MAX);
            let this = ResourceRoom {
                hard,
                left_behind,
                need,
                runs,
            };
            by_resource
                .entry(key.clone())
                .and_modify(|r| {
                    if this.runs < r.runs {
                        *r = this;
                    }
                })
                .or_insert(this);
        }
    }
    let runs = by_resource.values().map(|r| r.runs).min()?;
    Some(Room { runs, by_resource })
}

/// Why the quotas leave room for no run, for the jobs they hold back: each resource without room,
/// with what is left behind of what it allows, and what one run needs.
pub fn no_room_why(room: &Room) -> String {
    let amount = |resource: &str, v: i64| {
        if resource.ends_with("memory") || resource.ends_with("storage") {
            format!("{:.1}Gi", v as f64 / (1u64 << 30) as f64)
        } else if resource.ends_with("cpu") {
            format!("{v}m")
        } else {
            v.to_string()
        }
    };
    let full: Vec<String> = room
        .by_resource
        .iter()
        .filter(|(_, r)| r.runs == 0)
        .map(|(k, r)| {
            if r.need > r.hard {
                format!(
                    "{k}: a run needs {} and the quota allows {}",
                    amount(k, r.need),
                    amount(k, r.hard)
                )
            } else {
                format!(
                    "{k}: {} of {} left behind, {} needed per run",
                    amount(k, r.left_behind),
                    amount(k, r.hard),
                    amount(k, r.need)
                )
            }
        })
        .collect();
    format!("the quotas leave room for no run ({})", full.join("; "))
}

/// The most a `QED_MAX_RUNS` may name.
pub const MOST_RUNS: u32 = 256;

/// `QED_MAX_RUNS`: the most verify runs at once across workers, from 1 to [`MOST_RUNS`]. Unset or
/// empty is `None`: the quotas alone decide, as before.
pub fn max_runs(value: Option<&str>) -> anyhow::Result<Option<u32>> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    v.parse::<u32>()
        .ok()
        .filter(|n| (1..=MOST_RUNS).contains(n))
        .map(Some)
        .ok_or_else(|| {
            anyhow::anyhow!("QED_MAX_RUNS is {v:?}: give a whole number from 1 to {MOST_RUNS}")
        })
}

/// What the job loops lease verify jobs within: the runs the quotas leave (`measured`), at most
/// `max_runs` when it is set, less the `reserved` runs the library replay keeps. The cap holds
/// whatever the quotas say, also when no quota limits a run or no reading is fresh. Slots are no
/// runs: what they hold of the quotas lowers `measured`, never the cap.
pub fn lease_of(measured: Option<&Room>, max_runs: Option<u32>, reserved: u32) -> Lease {
    let runs = match (measured.map(|r| r.runs), max_runs) {
        (Some(room), Some(most)) => room.min(most),
        (Some(room), None) => room,
        (None, Some(most)) => most,
        (None, None) => return Lease::Any,
    };
    Lease::Within(runs.saturating_sub(reserved))
}

/// What the job loops lease verify jobs within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lease {
    /// The room is not read yet: no verify job is leased; other jobs are.
    Unread,
    /// At most this many verify jobs at once, across workers.
    Within(u32),
    /// No limit: no quota limits a run, or no read has succeeded for a minute.
    Any,
}

impl Lease {
    /// The budget `jobs::claim_within` takes.
    pub fn budget(self) -> Option<i64> {
        match self {
            Lease::Unread => Some(0),
            Lease::Within(runs) => Some(i64::from(runs)),
            Lease::Any => None,
        }
    }
}

/// The room leasing uses, from the measurements so far. A failed measurement keeps the last good
/// one for [`Reading::STALE`], so that one slow answer does not lift the limit; after that leasing
/// is not limited, and the wait for room keeps refused runs from using attempts.
#[derive(Debug, Default)]
pub struct Reading {
    last: Option<(Instant, Option<Room>)>,
    failures: u32,
}

impl Reading {
    /// Six measurements in a row that failed.
    pub const STALE: Duration = Duration::from_secs(60);

    /// The room after a measurement at `now` that read `room`.
    pub fn read(&mut self, now: Instant, room: Option<Room>) -> Option<Room> {
        self.last = Some((now, room.clone()));
        self.failures = 0;
        room
    }

    /// The room after a measurement at `now` that failed.
    pub fn failed(&mut self, now: Instant) -> Option<Room> {
        self.failures += 1;
        match &self.last {
            Some((at, room)) if now.duration_since(*at) < Self::STALE => room.clone(),
            _ => None,
        }
    }

    /// When the last measurement succeeded.
    pub fn last_good(&self) -> Option<Instant> {
        self.last.as_ref().map(|(at, _)| *at)
    }

    /// Measurements that failed since the last that succeeded.
    pub fn failures(&self) -> u32 {
        self.failures
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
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
        fn steps_at_once(&self) -> usize {
            6
        }

        fn minimum_step_timeout(&self) -> std::time::Duration {
            std::time::Duration::from_secs(60)
        }
    }

    #[test]
    fn watched_keeps_the_executors_parallel_step_limit() {
        let inner = scripted(vec![]);
        assert_eq!(Watched::new(&inner).steps_at_once(), 6);
        assert_eq!(
            Watched::new(&inner).minimum_step_timeout(),
            std::time::Duration::from_secs(60)
        );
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
            Err(anyhow::Error::new(NoRoom::new(quota, Duration::ZERO)).context("collect")),
            Ok(Outcome::default()),
        ]);
        let watched = Watched::new(&inner);
        step(&watched).await.unwrap();
        assert_eq!(watched.refused(), None);
        let e = step(&watched).await.unwrap_err();
        assert_eq!(no_room(&e), Some(&NoRoom::new(quota, Duration::ZERO)));
        assert_eq!(watched.refused().map(|r| r.why).as_deref(), Some(quota));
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
        assert_eq!(watched.refused(), None);
    }

    /// Runs batches in a sandbox they share, answering each command from `script`.
    struct Shared(Scripted);

    #[async_trait]
    impl Executor for Shared {
        async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
            self.0.run(cmd, log).await
        }
        async fn run_batch(
            &self,
            batch: Vec<qed_verify::group::BatchCommand>,
        ) -> Vec<anyhow::Result<Outcome>> {
            let mut out = Vec::new();
            for c in batch {
                let mut o = self.0.run(c.cmd, c.log).await;
                if let Ok(o) = &mut o {
                    o.exit_code = Some(7);
                }
                out.push(o);
            }
            out
        }
        fn batches_share_a_sandbox(&self) -> bool {
            true
        }
        fn batch_sandbox(&self) -> String {
            "shared".into()
        }
        fn sandbox(&self) -> String {
            self.0.sandbox()
        }
        fn image(&self) -> String {
            self.0.image()
        }
        fn host(&self) -> String {
            self.0.host()
        }
    }

    fn batch(n: usize) -> Vec<qed_verify::group::BatchCommand> {
        (0..n)
            .map(|_| qed_verify::group::BatchCommand {
                cmd: cmd(),
                log: tokio::sync::mpsc::channel(1).0,
                batch: "b".into(),
            })
            .collect()
    }

    /// A watched executor's batches reach its own `run_batch` and share its sandbox, and a
    /// refusal in a batch is remembered as one of a step alone is.
    #[tokio::test]
    async fn batches_pass_through_and_their_refusals_are_remembered() {
        let quota = "no node had room for the batch";
        let inner = Shared(scripted(vec![
            Ok(Outcome::default()),
            Err(NoRoom::new(quota, Duration::ZERO).into()),
        ]));
        let watched = Watched::new(&inner);
        assert!(watched.batches_share_a_sandbox());
        assert_eq!(watched.batch_sandbox(), "shared");
        let out = watched.run_batch(batch(2)).await;
        assert_eq!(out[0].as_ref().unwrap().exit_code, Some(7));
        assert!(no_room(out[1].as_ref().unwrap_err()).is_some());
        assert_eq!(watched.refused().map(|r| r.why).as_deref(), Some(quota));
        let out = watched.run_batch(batch(3)).await;
        assert_eq!(out.len(), 3);
        assert!(
            out.iter()
                .all(|o| o.as_ref().is_err_and(|e| no_room(e).is_some()))
        );
        assert_eq!(
            inner.0.asked.load(Ordering::SeqCst),
            2,
            "nothing is asked after"
        );
    }

    /// Waits as a step does for room, then gives up for lack of it.
    struct Slow;

    #[async_trait]
    impl Executor for Slow {
        async fn run(&self, _cmd: Command, _log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Err(NoRoom::new("no node had room", Duration::from_millis(200)).into())
        }
        fn sandbox(&self) -> String {
            "slow".into()
        }
        fn image(&self) -> String {
            "image".into()
        }
        fn host(&self) -> String {
            "host".into()
        }
    }

    /// The wait for room counts the time the refused step waited for it.
    #[tokio::test]
    async fn a_refusal_says_how_long_the_step_waited() {
        let watched = Watched::new(&Slow);
        assert!(step(&watched).await.is_err());
        let r = watched.refused().unwrap();
        assert_eq!(r.why, "no node had room");
        assert_eq!(r.waited, Duration::from_millis(200));
    }

    fn volume(run: &str) -> Labelled {
        Labelled {
            job: false,
            name: format!("qed-run-{run}"),
            run: run.into(),
        }
    }

    fn quota(entries: &[(&str, i64, i64)]) -> Quota {
        Quota {
            hard: entries
                .iter()
                .map(|(k, h, _)| (k.to_string(), *h))
                .collect(),
            used: entries
                .iter()
                .map(|(k, _, u)| (k.to_string(), *u))
                .collect(),
        }
    }

    const GI: i64 = 1 << 30;

    /// What production needs per run: one claim, one pod, 10 GiB and one CPU.
    fn need() -> BTreeMap<String, i64> {
        BTreeMap::from([
            ("persistentvolumeclaims".into(), 1),
            ("pods".into(), 1),
            ("requests.memory".into(), 10 * GI),
            ("requests.cpu".into(), 1000),
        ])
    }

    fn pod(run: &str, memory: i64) -> RunPod {
        RunPod {
            run: run.into(),
            counts: BTreeMap::from([
                ("pods".into(), 1),
                ("requests.memory".into(), memory),
                ("requests.cpu".into(), 1000),
            ]),
        }
    }

    /// 7 Dec 2026: volumes of runs that had ended held the quota's claims. They are left behind, and
    /// the room for new runs is what they leave.
    #[test]
    fn volumes_no_running_run_holds_take_room() {
        let running: HashSet<String> = ["a", "b"].map(String::from).into();
        let mut listed = vec![volume("a"), volume("b"), volume("ended")];
        listed.push(Labelled {
            job: true,
            name: "qed-a-0001-step".into(),
            run: "a".into(),
        });
        let claims = |used| [quota(&[("persistentvolumeclaims", 8, used)])];
        let r = room(&claims(3), &need(), &listed, &[], &running).unwrap();
        assert_eq!(r.runs, 7);
        assert_eq!(r.by_resource["persistentvolumeclaims"].left_behind, 1);

        // A claim the quota counts but no run label names (another tool's) takes room too.
        let r = room(&claims(4), &need(), &listed, &[], &running).unwrap();
        assert_eq!(r.runs, 6);

        // Seven stuck volumes, as at 14:01: one place for a run.
        let stuck: Vec<Labelled> = (0..7).map(|i| volume(&format!("old{i}"))).collect();
        let r = room(&claims(7), &need(), &stuck, &[], &running).unwrap();
        assert_eq!(r.runs, 1);
        let r = room(&claims(9), &need(), &stuck, &[], &HashSet::new()).unwrap();
        assert_eq!(r.runs, 0);
    }

    /// The quota of 7 Dec 2026 holds 8 claims and 80 GiB, and the warm DaemonSets' pods count
    /// against the memory: so 8 runs never all fit with a 10 GiB step each, and the eighth step's
    /// pod would wait for room and lose its run. The room is the least over every resource a run
    /// needs, so the worker leases 7.
    #[test]
    fn the_resource_with_the_least_room_sets_the_number_of_runs() {
        let running: HashSet<String> = ["a"].map(String::from).into();
        let warm = 4 * 2 * (64 << 20);
        let quotas = [quota(&[
            ("persistentvolumeclaims", 8, 1),
            ("pods", 16, 9),
            ("requests.memory", 80 * GI, 10 * GI + warm),
            ("requests.cpu", 24_000, 1000 + 800),
            ("services", 0, 0),
        ])];
        let r = room(
            &quotas,
            &need(),
            &[volume("a")],
            &[pod("a", 10 * GI)],
            &running,
        )
        .unwrap();
        assert_eq!(r.runs, 7);
        let memory = r.by_resource["requests.memory"];
        assert_eq!((memory.left_behind, memory.runs), (warm, 7));
        assert_eq!(r.by_resource["persistentvolumeclaims"].runs, 8);
        assert_eq!(r.by_resource["pods"].runs, 8);
        assert!(!r.by_resource.contains_key("services"), "a run needs none");

        // With 81 GiB all eight fit.
        let quotas = [quota(&[
            ("persistentvolumeclaims", 8, 1),
            ("requests.memory", 81 * GI, 10 * GI + warm),
        ])];
        let r = room(
            &quotas,
            &need(),
            &[volume("a")],
            &[pod("a", 10 * GI)],
            &running,
        )
        .unwrap();
        assert_eq!(r.runs, 8);

        // Of two quotas on the same resource, the one with less room counts.
        let quotas = [
            quota(&[("persistentvolumeclaims", 8, 0)]),
            quota(&[("persistentvolumeclaims", 3, 0)]),
        ];
        assert_eq!(room(&quotas, &need(), &[], &[], &running).unwrap().runs, 3);
        // No quota on anything a run needs: no limit.
        assert_eq!(
            room(&[quota(&[("services", 0, 0)])], &need(), &[], &[], &running),
            None
        );
    }

    /// `QED_MAX_RUNS` caps the runs whatever the quotas leave: with stubbi/cloud#496's quota of
    /// 211 pods, 180 CPU and 340Gi the room is far more than the four runs Hetzner's budget allows.
    /// Slots, pods of no run, are left behind: they lower the quotas' room, never the cap.
    #[test]
    fn the_cap_holds_the_runs_whatever_the_quotas_leave() {
        assert_eq!(max_runs(None).unwrap(), None);
        assert_eq!(max_runs(Some(" ")).unwrap(), None);
        assert_eq!(max_runs(Some("4")).unwrap(), Some(4));
        for bad in ["0", "257", "four", "-1"] {
            assert!(max_runs(Some(bad)).is_err(), "{bad}");
        }
        let running: HashSet<String> = ["a"].map(String::from).into();
        // Run a holds one pod; 40 slots of 1 CPU and 2 GiB and 32 holders hold the rest.
        let slots = 40;
        let quotas = |slots: i64| {
            [quota(&[
                ("persistentvolumeclaims", 16, 1),
                ("pods", 211, 1 + 32 + slots),
                ("requests.memory", 340 * GI, 10 * GI + slots * 2 * GI),
                ("requests.cpu", 180_000, 1000 + 320 + slots * 1000),
            ])]
        };
        let measured = |slots| {
            room(
                &quotas(slots),
                &need(),
                &[volume("a")],
                &[pod("a", 10 * GI)],
                &running,
            )
        };
        let wide = measured(slots).unwrap();
        assert_eq!(wide.runs, 16, "the claims bind first: {wide:?}");
        assert_eq!(
            wide.by_resource["pods"].left_behind,
            32 + slots,
            "slots are left behind"
        );
        assert_eq!(lease_of(Some(&wide), None, 0), Lease::Within(16));
        assert_eq!(lease_of(Some(&wide), Some(4), 0), Lease::Within(4));
        // The library replay's run is one of the four.
        assert_eq!(lease_of(Some(&wide), Some(4), 1), Lease::Within(3));
        // More slots lower the quotas' room, not the cap, until the quotas leave fewer.
        let full = measured(160).unwrap();
        assert_eq!(full.runs, 2);
        assert_eq!(lease_of(Some(&full), Some(4), 0), Lease::Within(2));
        // No quota on what a run needs, or no fresh reading: the cap still holds.
        assert_eq!(lease_of(None, Some(4), 0), Lease::Within(4));
        assert_eq!(lease_of(None, None, 0), Lease::Any);
        assert_eq!(lease_of(None, Some(4), 1), Lease::Within(3));
    }

    #[test]
    fn a_zero_room_says_which_resource_is_full() {
        let full = ResourceRoom {
            hard: 8,
            left_behind: 8,
            need: 1,
            runs: 0,
        };
        let memory = ResourceRoom {
            hard: 80 * GI,
            left_behind: 75 * GI,
            need: 10 * GI,
            runs: 0,
        };
        let cpu = ResourceRoom {
            hard: 1000,
            left_behind: 0,
            need: 2000,
            runs: 0,
        };
        let room = Room {
            runs: 0,
            by_resource: [
                ("persistentvolumeclaims".to_string(), full),
                ("requests.memory".to_string(), memory),
                ("pods".to_string(), ResourceRoom { runs: 4, ..full }),
                ("requests.cpu".to_string(), cpu),
            ]
            .into(),
        };
        assert_eq!(
            no_room_why(&room),
            "the quotas leave room for no run (persistentvolumeclaims: 8 of 8 left behind, 1 \
             needed per run; requests.cpu: a run needs 2000m and the quota allows 1000m; \
             requests.memory: 75.0Gi of 80.0Gi left behind, 10.0Gi needed per run)"
        );
    }

    /// One failed read keeps the last room; a minute of them ends it, so a stale room never limits
    /// leasing for long.
    #[test]
    fn a_reading_goes_stale_after_a_minute_of_failures() {
        let start = Instant::now();
        let mut reading = Reading::default();
        assert_eq!(reading.failed(start), None, "never read");
        let one = Room {
            runs: 1,
            by_resource: BTreeMap::new(),
        };
        assert_eq!(reading.read(start, Some(one.clone())), Some(one.clone()));
        assert_eq!(
            reading.failed(start + Duration::from_secs(30)),
            Some(one.clone())
        );
        assert_eq!(reading.failed(start + Reading::STALE), None);
        assert_eq!((reading.last_good(), reading.failures()), (Some(start), 2));
        assert_eq!(reading.read(start + Reading::STALE, None), None);
        assert_eq!(reading.failures(), 0);
    }
}
