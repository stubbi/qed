//! Taking up the step Jobs of a run whose worker stopped (ADR 0053).
//!
//! Each step Job carries its identity: the SHA-256 of its Job spec without what the API server
//! adds, its name, placement and deletion after it ends, with the step dir numbered 0, and of the
//! digest of its inputs as staged. A worker that finds the Job computes its identity again from the
//! Job's own spec as the API server returns it, and follows it only when it matches. Each attempt that ended and whose
//! outputs were copied back and checked is written to the run's journal, with the digests of its
//! log and its archive in the staging bucket, before its Job is deleted. A worker that takes the
//! run up starts its pipeline from the first step. For each attempt it computes the identity the
//! Job would have, and uses the journal's entry, or follows a step Job of the run that is still in
//! the cluster, only when the identities match: the attempt is the one a fresh run would make.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use k8s_openapi::api::batch::v1::Job;
use qed_verify::collect::Index;
use qed_verify::local::{Command, Outcome};
use qed_verify::telemetry::{KubernetesAttemptTiming, KubernetesPodTiming};
use qed_verify::transfer::Item;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{KubeExecutor, Run, places, spec};
use anyhow::Context as _;
use serde_json::{Value, json};

pub(super) const IDENTITY: &str = "qed.so/identity";
pub(super) const INPUTS: &str = "qed.so/inputs-sha256";
pub(super) const RESERVATION: &str = "qed.so/reservation";

/// The identity's format: the second hashes the Job spec as the API server stores it, so that a
/// worker can compute it again from a Job it lists.
const IDENTITY_FORMAT: &str = "qed.step-job/v2";

/// The labels the API server adds to a Job's pod template.
const GENERATED_LABELS: [&str; 4] = [
    "batch.kubernetes.io/job-name",
    "batch.kubernetes.io/controller-uid",
    "job-name",
    "controller-uid",
];

/// The most log of one attempt the journal keeps. An attempt with more is not journaled, and a
/// worker that takes up its run runs it again.
pub(super) const LOG_CAP: usize = 16 << 20;

/// How often a step that waits for memory held by a step Job of a stopped worker asks whether the
/// Job ended.
pub(super) const ORPHAN_POLL: Duration = Duration::from_secs(10);

/// Where a run's journal is kept: PostgreSQL in the worker (`run_step_journal`).
#[async_trait]
pub trait Journal: Send + Sync {
    async fn get(&self, run: &str, identity: &str) -> anyhow::Result<Option<serde_json::Value>>;
    async fn put(&self, run: &str, identity: &str, entry: &serde_json::Value)
    -> anyhow::Result<()>;
}

/// The journal in PostgreSQL.
pub struct PgJournal(pub sqlx::PgPool);

#[async_trait]
impl Journal for PgJournal {
    async fn get(&self, run: &str, identity: &str) -> anyhow::Result<Option<serde_json::Value>> {
        qed_core::db::runs::journal_entry(&self.0, Uuid::parse_str(run)?, identity).await
    }

    async fn put(
        &self,
        run: &str,
        identity: &str,
        entry: &serde_json::Value,
    ) -> anyhow::Result<()> {
        qed_core::db::runs::journal(&self.0, Uuid::parse_str(run)?, identity, entry).await
    }
}

/// A journal in memory, for tests.
#[derive(Default)]
pub struct MemoryJournal(pub Mutex<BTreeMap<(String, String), serde_json::Value>>);

#[async_trait]
impl Journal for MemoryJournal {
    async fn get(&self, run: &str, identity: &str) -> anyhow::Result<Option<serde_json::Value>> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(run.to_string(), identity.to_string()))
            .cloned())
    }

    async fn put(
        &self,
        run: &str,
        identity: &str,
        entry: &serde_json::Value,
    ) -> anyhow::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry((run.to_string(), identity.to_string()))
            .or_insert_with(|| entry.clone());
        Ok(())
    }
}

/// While the worker may still change a run's Jobs and volume: until shortly before the lease could
/// have run out, counted on the worker's own clock from when it asked for the claim or the last
/// renewal that succeeded. The database counts the lease from when the request reached it, which
/// is later. A worker whose lease may have run out makes no Job, copy or deletion, so that the
/// next worker, which may have taken the run up, is alone on its volume (ADR 0053, decision 10).
#[derive(Clone)]
pub struct Fence(Arc<FenceState>);

/// How long before its lease could run out a fence ends: ten seconds, or a quarter of a shorter
/// lease. A deletion or copy asked for just before the end has that long to take effect before
/// the next worker could even find the job ready.
fn fence_slack(lease: Duration) -> Duration {
    (lease / 4).min(Duration::from_secs(10))
}

struct FenceState {
    until: Mutex<Instant>,
    margin: Duration,
    revoked: AtomicBool,
}

impl Fence {
    /// A fence for a lease of `lease_secs` that was granted just now.
    pub fn new(lease_secs: i64) -> Fence {
        Fence::since(lease_secs, Instant::now())
    }

    /// A fence for a lease of `lease_secs` granted by a request sent at `asked`.
    pub fn since(lease_secs: i64, asked: Instant) -> Fence {
        let lease = Duration::from_secs(u64::try_from(lease_secs).unwrap_or(0));
        let margin = lease - fence_slack(lease);
        Fence(Arc::new(FenceState {
            until: Mutex::new(asked + margin),
            margin,
            revoked: AtomicBool::new(false),
        }))
    }

    /// The lease was renewed by a request sent at `at`.
    pub fn renewed(&self, at: Instant) {
        let mut until = self.0.until.lock().unwrap_or_else(|e| e.into_inner());
        *until = (*until).max(at + self.0.margin);
    }

    /// The lease is lost or the worker put the job back: nothing more.
    pub fn revoke(&self) {
        self.0.revoked.store(true, Ordering::SeqCst);
    }

    /// Whether `other` is this fence.
    pub fn same(&self, other: &Fence) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Fails once the fence no longer holds, for `run`.
    pub(super) fn check(&self, run: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.holds(),
            "the lease of run {run} may have run out; another worker may have taken it up"
        );
        Ok(())
    }

    /// Whether the worker may still change the run.
    pub fn holds(&self) -> bool {
        !self.0.revoked.load(Ordering::SeqCst)
            && Instant::now() < *self.0.until.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The SHA-256 of the canonical JSON of `items`: what a step's mounts hold.
pub(super) fn inputs_sha256(items: &BTreeMap<String, Item>) -> anyhow::Result<String> {
    Ok(qed_core::canonical::sha256_of(&serde_json::to_value(
        items,
    )?)?)
}

/// The identity of a step Job: its spec, from `template` (the Job as [`spec::step_job`] makes it
/// with the step dir numbered 0 and before any placement), and the digest of its inputs.
pub(super) fn identity(template: &Job, inputs_sha256: &str) -> anyhow::Result<String> {
    let spec = serde_json::to_value(template.spec.as_ref().context("a Job without a spec")?)?;
    identity_of(
        &identity_spec(&spec, "qed-identity", "", 0, false)?,
        inputs_sha256,
    )
}

pub(super) fn identity_of(spec: &Value, inputs_sha256: &str) -> anyhow::Result<String> {
    Ok(qed_core::canonical::sha256_of(&json!({
        "format": IDENTITY_FORMAT,
        "spec": spec,
        "inputs_sha256": inputs_sha256,
    }))?)
}

/// A step Job's spec as its identity has it: as the API server stores it, without the defaults
/// and the selector and labels the server adds, the node its pod prefers or requires, and when the
/// Job is deleted after it ends, with its step directory numbered 0 where it is numbered `seq`.
/// `name` and `uid` are the Job's, for the selector and labels; `admitted` for a Job as the API
/// server returns it, which has them. The rest stays: its template's own labels, which the network
/// policies select on, its image, command, mounts, volumes, deadlines and profile.
pub(super) fn identity_spec(
    spec: &Value,
    name: &str,
    uid: &str,
    seq: u32,
    admitted: bool,
) -> anyhow::Result<Value> {
    let mut spec = spec.clone();
    let mut own = spec["template"]["metadata"]["labels"]
        .as_object()
        .context("a step Job without labels")?
        .clone();
    for key in GENERATED_LABELS {
        own.remove(key);
    }
    let own = Value::Object(own);
    spec.as_object_mut()
        .context("a Job spec that is not an object")?
        .remove("ttlSecondsAfterFinished");
    let pod = spec["template"]["spec"]
        .as_object_mut()
        .context("a Job without a pod spec")?;
    if let Some(affinity) = pod.remove("affinity") {
        anyhow::ensure!(
            placement_only(&affinity),
            "the Job's affinity is not a node's"
        );
    }
    if let Some(mounts) = pod
        .get_mut("containers")
        .and_then(|c| c.get_mut(0))
        .and_then(|c| c.get_mut("volumeMounts"))
        .and_then(Value::as_array_mut)
    {
        for m in mounts
            .iter_mut()
            .filter(|m| m["mountPath"] == spec::STEP_OUT)
        {
            anyhow::ensure!(
                m["subPath"] == spec::step_dir(seq).as_str(),
                "the Job's step directory is not its own"
            );
            m["subPath"] = json!(spec::step_dir(0));
        }
    }
    let mut out = super::strict_dependency::normalize_job(spec, name, uid, &own, admitted, false)?;
    out["template"]["metadata"] = json!({ "labels": own });
    Ok(out)
}

/// Whether `affinity` only places the pod on named nodes, as the executor sets it.
fn placement_only(affinity: &Value) -> bool {
    let fields_only = |term: &Value| {
        term.as_object()
            .is_some_and(|t| t.keys().all(|k| k == "matchFields"))
            && term["matchFields"].as_array().is_some_and(|f| {
                f.iter().all(|r| {
                    r["key"] == "metadata.name"
                        && r["operator"] == "In"
                        && r.as_object().is_some_and(|r| r.len() == 3)
                })
            })
    };
    let Some(a) = affinity.as_object() else {
        return false;
    };
    let Some(node) = a.get("nodeAffinity").and_then(Value::as_object) else {
        return a.is_empty();
    };
    a.len() == 1
        && node.iter().all(|(k, v)| match k.as_str() {
            "preferredDuringSchedulingIgnoredDuringExecution" => {
                v.as_array().is_some_and(|terms| {
                    terms.iter().all(|t| {
                        t.as_object().is_some_and(|t| t.len() == 2)
                            && t["weight"].is_number()
                            && fields_only(&t["preference"])
                    })
                })
            }
            "requiredDuringSchedulingIgnoredDuringExecution" => {
                v.as_object().is_some_and(|r| r.len() == 1)
                    && v["nodeSelectorTerms"]
                        .as_array()
                        .is_some_and(|terms| terms.iter().all(fields_only))
            }
            _ => false,
        })
}

/// The seq of a step Job of `run` named as the executor names it: `qed-<run>-<seq>-step`.
fn seq_of(name: &str, run: &str) -> Option<u32> {
    let digits = name
        .strip_prefix(&format!("qed-{}-", super::short(run)))?
        .strip_suffix("-step")?;
    let seq: u32 = digits.parse().ok()?;
    (format!("{seq:04}") == digits).then_some(seq)
}

/// What a step Job's pod reads and writes of the run's volume, by the mounts of its spec.
fn run_mounts(spec: &Value) -> Option<(Vec<String>, Vec<String>)> {
    let (mut reads, mut writes) = (Vec::new(), Vec::new());
    for m in spec["template"]["spec"]["containers"][0]["volumeMounts"].as_array()? {
        if m["name"] != "run" {
            continue;
        }
        let sub = m["subPath"].as_str().filter(|s| !s.is_empty())?;
        qed_verify::transfer::check_rel(sub).ok()?;
        if m["readOnly"] == true {
            reads.push(sub.to_string());
        } else {
            writes.push(sub.to_string());
        }
    }
    Some((reads, writes))
}

/// Whether the journal and adoption may stand for an attempt of `cmd`. A counted replay retry's
/// deadline depends on when it is submitted, and a strict dependency readback deletes its Job by
/// UID: neither is the same Job twice. A step with network (a fetch) reads what it fetched from
/// its own log, which a Job followed late may not have whole, and costs little to run again.
pub(super) fn adoptable(job: &Job, cmd: &Command) -> bool {
    cmd.replay_retry_deadline.is_none() && !cmd.network && !super::strict_dependency::selected(job)
}

/// What the journal keeps of an attempt (ADR 0053, decision 5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Entry {
    pub format: String,
    pub identity_sha256: String,
    /// The step Job that ran the attempt.
    pub job: String,
    pub seq: u32,
    pub outcome: Ended,
    pub timing: KubernetesAttemptTiming,
    pub log: Logged,
    /// What the attempt's copy back brought, when it made one.
    pub out: Option<CopiedOut>,
}

/// v2 keeps how the pod ended as the API server gave it, where v1 kept how its worker read that.
pub(super) const ENTRY_FORMAT: &str = "qed.step-journal/v2";

/// The log of an attempt, in the staging bucket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Logged {
    pub key: String,
    pub bytes: u64,
    pub sha256: String,
}

/// An attempt's copy back: the `collect` Job's name, under which its archive is staged, the paths
/// it brought, the checked index, and the special files among them, relative to the run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CopiedOut {
    pub name: String,
    pub paths: Vec<String>,
    pub index: Index,
    pub special_files: Vec<String>,
}

/// How an attempt's Job ended, as the worker that ran it saw it: its pod's status as the API server
/// gave it ([`super::cluster::ended_status`]), and what the worker measured. A worker that takes up
/// the run reads the status with its own [`super::cluster::outcome_of`], so that an attempt counts
/// as the worker that counts it reads its end, whatever build ran it (ADR 0053).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Ended {
    pub status: k8s_openapi::api::core::v1::PodStatus,
    pub wall_ms: u64,
    /// Whether its log stream ended, and whether its worker took its log for less than all.
    pub log_eof: bool,
    pub log_incomplete: bool,
    pub kubernetes_pod_timing: Option<KubernetesPodTiming>,
}

impl Ended {
    pub fn of(o: &Outcome, status: k8s_openapi::api::core::v1::PodStatus) -> Ended {
        Ended {
            status,
            wall_ms: o.wall_ms,
            log_eof: !o.log_transport_interrupted,
            log_incomplete: o.log_incomplete,
            kubernetes_pod_timing: o.kubernetes_pod_timing.clone(),
        }
    }

    pub fn outcome(self, dir: &Path, special_files: &[String]) -> Outcome {
        let pod = k8s_openapi::api::core::v1::Pod {
            status: Some(self.status),
            ..Default::default()
        };
        let read = super::cluster::outcome_of(&pod, self.wall_ms, self.log_eof);
        Outcome {
            // A log either worker took for incomplete is one.
            log_incomplete: read.log_incomplete || self.log_incomplete,
            kubernetes_pod_timing: self.kubernetes_pod_timing,
            special_files: special_files.iter().map(|p| dir.join(p)).collect(),
            ..read
        }
    }
}

/// A step Job of a run that a stopped worker left in the cluster, placed on a node.
#[derive(Debug)]
pub(super) struct Orphan {
    pub name: String,
    /// The Job's UID: a Job of the same name made since is another Job.
    pub uid: String,
    /// Computed again from the Job's own spec and the digest of its inputs.
    pub identity: String,
    pub seq: u32,
    /// What its pod reads and writes of the run's volume, by its spec's mounts.
    pub reads: Vec<String>,
    pub writes: Vec<String>,
    pub reservation: u64,
    pub node: String,
    pub ended: bool,
    /// The run's memory held for it while it runs.
    pub held_mib: Option<u32>,
    /// It counts as a live pod of the run.
    pub live: bool,
    /// Its paths, held on the run's volume until a step follows it to its end or it is deleted
    /// ([`places::Steps::hold_paths`]).
    pub hold: Option<u64>,
}

/// Whether `s` is a SHA-256 in lowercase hex.
fn is_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Orphan {
    /// The orphan a listed Job of `run` is: a step Job named as the executor names it, whose pod
    /// runs on a node and is the Job's own, and whose identity, computed again from its spec and
    /// the digest of its inputs, is the one it was made with. Its identity annotation is only
    /// compared; its reads and writes come from its spec.
    fn of(job: &super::cluster::KeptJob, run: &str) -> Option<Orphan> {
        let seq = seq_of(&job.name, run)?;
        let a = &job.annotations;
        let inputs = a.get(INPUTS).filter(|d| is_digest(d))?;
        let identity = match identity_spec(&job.spec, &job.name, &job.uid, seq, true)
            .and_then(|spec| identity_of(&spec, inputs))
        {
            Ok(identity) => identity,
            Err(error) => {
                tracing::warn!(job = %job.name, error = %format!("{error:#}"),
                    "a step Job's spec is not one the executor makes; it is deleted");
                return None;
            }
        };
        if a.get(IDENTITY) != Some(&identity) {
            tracing::warn!(job = %job.name,
                "a step Job's spec is not the one its identity names; it is deleted");
            return None;
        }
        let (reads, writes) = run_mounts(&job.spec)?;
        Some(Orphan {
            name: job.name.clone(),
            uid: job.uid.clone(),
            identity,
            seq,
            reads,
            writes,
            reservation: a.get(RESERVATION)?.parse().ok()?,
            node: job.node.clone()?,
            ended: job.ended,
            held_mib: None,
            live: false,
            hold: None,
        })
    }

    /// Whether a step that reads `reads` and writes `writes` would change what the orphan reads
    /// or writes, or read what it writes. Two that only read a path do not conflict.
    fn conflicts(&self, reads: &[String], writes: &[String]) -> bool {
        places::any_overlap(&self.writes, reads)
            || places::any_overlap(&self.writes, writes)
            || places::any_overlap(&self.reads, writes)
    }
}

/// What [`KubeExecutor::adopt`] found of a run, until the run's first step makes its state.
pub(super) struct Pending {
    pub generation: u32,
    pub orphans: Vec<Orphan>,
    /// The fence of the task that adopted the run.
    pub fence: Option<Fence>,
}

/// Whether what the executor holds of a run was made under `registered`, the registration of the
/// run's fence now: under that fence, or with no fence while none is registered.
pub(super) fn made_under(made: Option<&Fence>, registered: Option<&Fence>) -> bool {
    match (made, registered) {
        (Some(made), Some(registered)) => made.same(registered),
        (None, None) => true,
        _ => false,
    }
}

type Shared<T> = Arc<Mutex<T>>;

/// A task's registration of the fence of its run on this worker ([`KubeExecutor::fence`]). While
/// it lives no other task of the worker fences the run, so what the executor holds of the run
/// was made under it, by this task. Dropping it forgets that: what the task made in the cluster
/// stays, for `finish`, called before, to delete, or for the next worker to take up and the
/// reaper to remove.
#[must_use = "the run is fenced only while its registration lives"]
pub struct Registered {
    runs: Shared<std::collections::HashMap<std::path::PathBuf, Arc<Run>>>,
    pending: Shared<std::collections::HashMap<std::path::PathBuf, Pending>>,
    fences: Shared<std::collections::HashMap<String, Fence>>,
    assignments: Arc<super::assignment_observation::Tracker>,
    dir: std::path::PathBuf,
    run: Option<String>,
    fence: Fence,
}

impl Registered {
    /// The fence it registered.
    pub fn fence(&self) -> &Fence {
        &self.fence
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        let Some(id) = &self.run else {
            return;
        };
        let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut fences = self.fences.lock().unwrap_or_else(|e| e.into_inner());
        if !fences.get(id).is_some_and(|f| f.same(&self.fence)) {
            return;
        }
        fences.remove(id);
        if runs
            .get(&self.dir)
            .is_some_and(|r| made_under(r.fence.as_ref(), Some(&self.fence)))
        {
            runs.remove(&self.dir);
            self.assignments.forget(id);
        }
        if pending
            .get(&self.dir)
            .is_some_and(|p| made_under(p.fence.as_ref(), Some(&self.fence)))
        {
            pending.remove(&self.dir);
        }
    }
}

/// What a run taken up keeps of its earlier worker (ADR 0053).
pub(super) struct Adoption {
    pub orphans: Mutex<Vec<Orphan>>,
}

/// A step's share of its run's memory: a permit it waited for, or what a step Job it adopted held.
pub(super) enum StepMemory<'a> {
    None,
    Permit(#[allow(dead_code)] Option<tokio::sync::SemaphorePermit<'a>>),
    Held(&'a places::Steps, u32),
}

impl Drop for StepMemory<'_> {
    fn drop(&mut self) {
        if let StepMemory::Held(steps, mib) = self {
            steps.give_back(*mib);
        }
    }
}

/// What [`KubeExecutor::adopt`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Adopted {
    /// Step Jobs kept, to be followed when a step of the run matches them.
    pub kept: usize,
    /// Jobs deleted: copies, steps without a node or without an identity.
    pub removed: usize,
}

impl Run {
    /// Fails once the fence the run was made under no longer holds.
    pub(super) fn fenced(&self) -> anyhow::Result<()> {
        match &self.fence {
            Some(f) => f.check(&self.id),
            None => Ok(()),
        }
    }

    pub(super) fn resumed(&self) -> bool {
        self.adoption.is_some()
    }

    /// Take the orphan with identity `identity` out of the run's orphans.
    pub(super) fn take_orphan(&self, identity: &str) -> Option<Orphan> {
        let adoption = self.adoption.as_ref()?;
        let mut orphans = adoption.orphans.lock().unwrap_or_else(|e| e.into_inner());
        let i = orphans.iter().position(|o| o.identity == identity)?;
        Some(orphans.remove(i))
    }

    /// Give back what `orphan` held of the run's memory, placement and paths: a step followed it
    /// to its end, or it is gone.
    pub(super) fn release(&self, orphan: &mut Orphan) {
        self.pod_ended(orphan);
        if let Some(hold) = orphan.hold.take() {
            self.steps.let_go(hold);
        }
    }

    /// Give back what `orphan`'s pod held of the run's memory and placement once it ended. Its
    /// outputs stay held until a step copies them back or it is deleted.
    fn pod_ended(&self, orphan: &mut Orphan) {
        if let Some(mib) = orphan.held_mib.take() {
            self.steps.give_back(mib);
        }
        if std::mem::take(&mut orphan.live) {
            self.placement.leave();
        }
        if let Some(hold) = orphan.hold {
            self.steps.ended(hold);
        }
    }

    fn holds_for_orphans(&self) -> bool {
        self.adoption.as_ref().is_some_and(|a| {
            a.orphans
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|o| o.held_mib.is_some())
        })
    }
}

impl KubeExecutor {
    /// Use `journal` for the journal of each run's attempts (ADR 0053). Without one, no attempt is
    /// journaled and no Job is adopted.
    pub fn with_journal(mut self, journal: Arc<dyn Journal>, adopt_secs: i64) -> KubeExecutor {
        self.journal = Some(journal);
        self.step_ttl = Duration::from_secs(u64::try_from(adopt_secs).unwrap_or(0))
            + self.settings.ttl_after_finished;
        self
    }

    /// Fence the run in `dir` by `fence`, for the task that holds the registration this returns:
    /// once the fence no longer holds, the executor makes no Job or copy for the run and deletes
    /// nothing of it. One task of this worker at a time has a run: this fails while another
    /// registration of it lives, one whose claim's lease ran out and whose task has not stopped
    /// yet, or while the executor holds what such a task made of it (ADR 0053, decision 10). A
    /// task registers before it makes the run's directory, and keeps the registration until it
    /// removed it.
    pub fn fence(&self, dir: &Path, fence: Fence) -> anyhow::Result<Registered> {
        let run = run_of(dir);
        if let Some(id) = &run {
            let runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
            let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            let mut fences = self.fences.lock().unwrap_or_else(|e| e.into_inner());
            anyhow::ensure!(
                !fences.contains_key(id) && !runs.contains_key(dir) && !pending.contains_key(dir),
                "the run in {} is another task's",
                dir.display()
            );
            fences.insert(id.clone(), fence.clone());
        }
        Ok(Registered {
            runs: self.runs.clone(),
            pending: self.pending.clone(),
            fences: self.fences.clone(),
            assignments: self.assignments.clone(),
            dir: dir.to_path_buf(),
            run,
            fence,
        })
    }

    /// Revoke every fence: the worker puts its jobs back.
    pub fn revoke_fences(&self) {
        for f in self
            .fences
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            f.revoke();
        }
    }

    /// The fence of `run` as it is registered now.
    pub(super) fn fence_of(&self, run: &str) -> Option<Fence> {
        self.fences
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(run)
            .cloned()
    }

    /// Take up the run of `registered`, of the `generation`th worker to run it, before its first
    /// step:
    /// keep the step Jobs an earlier worker left in the cluster that have an identity and a node,
    /// to be followed by the steps they match, and delete the run's other Jobs and wait until
    /// they are gone. Its steps then treat what the volume holds as unknown until they copy it
    /// (ADR 0053, decisions 3 and 7). An error leaves the run to be abandoned.
    /// `registered` is the task's registration of the run's fence ([`Self::fence`]), which the
    /// run keeps.
    pub async fn adopt(&self, registered: &Registered, generation: u32) -> anyhow::Result<Adopted> {
        anyhow::ensure!(self.journal.is_some(), "this executor keeps no journal");
        let (dir, fence) = (registered.dir.as_path(), &registered.fence);
        let run = registered
            .run
            .clone()
            .ok_or_else(|| anyhow::anyhow!("{} is not a run directory", dir.display()))?;
        {
            let runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            let fences = self.fences.lock().unwrap_or_else(|e| e.into_inner());
            anyhow::ensure!(
                !runs.contains_key(dir) && !pending.contains_key(dir),
                "the run in {} is another task's",
                dir.display()
            );
            anyhow::ensure!(
                fences.get(&run).is_some_and(|f| f.same(fence)),
                "the run in {} is fenced by another task",
                dir.display()
            );
            fence.check(&run)?;
            pending.insert(
                dir.to_path_buf(),
                Pending {
                    generation,
                    orphans: Vec::new(),
                    fence: Some(fence.clone()),
                },
            );
        }
        let found = self.adopt_listed(&run, fence).await;
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        match found {
            Ok((orphans, removed)) => {
                let adopted = Adopted {
                    kept: orphans.len(),
                    removed,
                };
                if let Some(p) = pending.get_mut(dir) {
                    p.orphans = orphans;
                }
                Ok(adopted)
            }
            Err(e) => {
                pending.remove(dir);
                Err(e)
            }
        }
    }

    /// The orphans among the Jobs labelled with `run`, after deleting the others and waiting until
    /// they are gone, and how many were deleted, while `fence` holds.
    async fn adopt_listed(&self, run: &str, fence: &Fence) -> anyhow::Result<(Vec<Orphan>, usize)> {
        let mut removed = 0;
        let mut orphans = Vec::new();
        for job in self.cluster.jobs_of_run(run).await? {
            match Orphan::of(&job, run) {
                Some(o) => orphans.push(o),
                None => {
                    fence.check(run)?;
                    self.cluster.remove_job(&job.name, &job.uid).await?;
                    removed += 1;
                }
            }
        }
        // An adoption that outlived the lease fails: the run may be another worker's by now.
        fence.check(run)?;
        Ok((orphans, removed))
    }

    /// Hold the paths of the orphans on the run's volume, and the run's memory and placement for
    /// those that still run; delete those for which it has no room or that run on another node
    /// than the others.
    pub(super) async fn hold_orphans(&self, run: &Run) -> anyhow::Result<()> {
        let Some(adoption) = &run.adoption else {
            return Ok(());
        };
        let mut dropped = Vec::new();
        let node = {
            let mut orphans = adoption.orphans.lock().unwrap_or_else(|e| e.into_inner());
            for o in orphans.iter_mut() {
                let reads = if o.ended { Vec::new() } else { o.reads.clone() };
                o.hold = Some(
                    run.steps
                        .hold_paths(&o.name, &o.uid, reads, o.writes.clone()),
                );
            }
            let mut i = 0;
            while i < orphans.len() {
                let o = &mut orphans[i];
                if !o.ended {
                    o.held_mib = run.steps.hold(o.reservation);
                    o.live = o.held_mib.is_some() && run.placement.hold(&o.node);
                    if !o.live {
                        // What it holds goes once it is gone ([`Self::drop_orphan`]): its pod may
                        // still read and write its paths until then.
                        dropped.push(orphans.remove(i));
                        continue;
                    }
                }
                i += 1;
            }
            orphans
                .iter()
                .find(|o| o.live)
                .or(orphans.first())
                .map(|o| o.node.clone())
        };
        if node.is_some() {
            run.volume.lock().await.node = node;
        }
        for o in dropped {
            self.drop_orphan(run, o).await?;
        }
        Ok(())
    }

    /// Delete an orphan no step takes up, and give back what it held once it is gone.
    pub(super) async fn drop_orphan(&self, run: &Run, mut o: Orphan) -> anyhow::Result<()> {
        run.fenced()?;
        let removed = self.cluster.remove_job(&o.name, &o.uid).await;
        if removed.is_ok() {
            run.release(&mut o);
        }
        crate::metrics::step_adopted("orphan");
        removed
    }

    /// Delete the orphans of `run` that a step reading `reads` and writing `writes` conflicts
    /// with: it would change what the orphan reads or writes, or read what it writes (ADR 0053,
    /// decision 8). An orphan that only reads what the step reads stays, and the step's copy onto
    /// the volume waits until its pod ended. With `taken`, also an orphan a step took and has not
    /// followed yet: that step holds no path, so its follow then fails and its attempt runs again.
    pub(super) async fn drop_conflicting(
        &self,
        run: &Run,
        reads: &[String],
        writes: &[String],
        taken: bool,
    ) -> anyhow::Result<()> {
        let Some(adoption) = &run.adoption else {
            return Ok(());
        };
        let conflicting: Vec<Orphan> = {
            let mut orphans = adoption.orphans.lock().unwrap_or_else(|e| e.into_inner());
            let (out, keep): (Vec<_>, Vec<_>) =
                orphans.drain(..).partition(|o| o.conflicts(reads, writes));
            *orphans = keep;
            out
        };
        for o in conflicting {
            self.drop_orphan(run, o).await?;
        }
        if taken {
            for (hold, job, uid) in run.steps.conflicting_holds(reads, writes) {
                run.fenced()?;
                self.cluster.remove_job(&job, &uid).await?;
                run.steps.let_go(hold);
                crate::metrics::step_adopted("orphan");
            }
        }
        Ok(())
    }

    /// The run's memory for a step: at once when it is free, and otherwise once it is, asking now
    /// and then whether the orphans that hold some of it have ended.
    pub(super) async fn memory_for<'a>(&self, run: &'a Run, bytes: u64) -> StepMemory<'a> {
        loop {
            if let Some(p) = run.steps.try_memory(bytes) {
                return StepMemory::Permit(Some(p));
            }
            if !run.holds_for_orphans() {
                return StepMemory::Permit(run.steps.memory(bytes).await);
            }
            tokio::select! {
                p = run.steps.memory(bytes) => return StepMemory::Permit(p),
                () = tokio::time::sleep(ORPHAN_POLL) => self.release_ended(run).await,
            }
        }
    }

    /// Give back what the orphans whose pods ended held of the run's memory and placement, and
    /// of the paths they read.
    pub(super) async fn release_ended(&self, run: &Run) {
        let Some(adoption) = &run.adoption else {
            return;
        };
        let running: Vec<(String, String)> = adoption
            .orphans
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|o| o.held_mib.is_some())
            .map(|o| (o.name.clone(), o.uid.clone()))
            .collect();
        for (name, uid) in running {
            if self.cluster.job_ended(&name, &uid).await.unwrap_or(false) {
                let mut orphans = adoption.orphans.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(o) = orphans.iter_mut().find(|o| o.name == name) {
                    o.ended = true;
                    run.pod_ended(o);
                }
            }
        }
        // An orphan a step took holds the paths it reads until its pod ended, too.
        for (hold, job, uid) in run.steps.reading_holds() {
            if self.cluster.job_ended(&job, &uid).await.unwrap_or(false) {
                run.steps.ended(hold);
            }
        }
    }

    /// The journal's entry for `identity` in `run`, when it is one this worker can read.
    pub(super) async fn journaled(&self, run: &Run, identity: &str) -> Option<Entry> {
        let journal = self.journal.as_ref()?;
        match journal.get(&run.id, identity).await {
            // An entry of another format is one this worker cannot read: the attempt runs again.
            Ok(Some(v)) if v["format"] != ENTRY_FORMAT => None,
            Ok(Some(v)) => match serde_json::from_value::<Entry>(v) {
                Ok(e) if e.identity_sha256 == identity => Some(e),
                Ok(_) => None,
                Err(error) => {
                    tracing::warn!(run = %run.id, %error, "a journal entry cannot be read; the attempt runs again");
                    None
                }
            },
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(run = %run.id, %error, "the journal cannot be read; the attempt runs again");
                None
            }
        }
    }

    /// Write an attempt to the journal: its log to the staging bucket, then its entry.
    pub(super) async fn journal_attempt(&self, run: &Run, mut entry: Entry, log: Vec<u8>) {
        let Some(journal) = &self.journal else { return };
        let key = format!("{}/journal/{}.log", run.id, entry.identity_sha256);
        entry.log = Logged {
            key: key.clone(),
            bytes: log.len() as u64,
            sha256: hex::encode(Sha256::digest(&log)),
        };
        let written = async {
            self.staging.put_bytes(&key, log).await?;
            journal
                .put(
                    &run.id,
                    &entry.identity_sha256,
                    &serde_json::to_value(&entry)?,
                )
                .await
        }
        .await;
        if let Err(error) = written {
            tracing::warn!(run = %run.id, job = %entry.job, error = %format!("{error:#}"),
                "the attempt is not in the journal; a worker that takes up the run runs it again");
        }
    }

    /// The step Job template of `cmd` for its identity, when the journal may stand for it.
    pub(super) fn identity_template(
        &self,
        run: &Run,
        dir: &Path,
        cmd: &Command,
    ) -> anyhow::Result<Option<Job>> {
        if self.journal.is_none() {
            return Ok(None);
        }
        let template = spec::step_job(
            &self.settings,
            "qed-identity",
            &run.id,
            &run.claim,
            dir,
            0,
            cmd,
        )?;
        Ok(adoptable(&template, cmd).then_some(template))
    }
}

/// Annotate a step Job with what a worker that takes up its run needs to match it to a step.
/// The identity is only compared with the one computed from the Job's spec; the digest of its
/// inputs, which only the worker that staged them can compute, and its reservation are read.
pub(super) fn annotate(job: &mut Job, identity: &str, inputs_sha256: &str, reservation: u64) {
    let a = job.metadata.annotations.get_or_insert_with(BTreeMap::new);
    a.insert(IDENTITY.into(), identity.into());
    a.insert(INPUTS.into(), inputs_sha256.into());
    a.insert(RESERVATION.into(), reservation.to_string());
}

/// The run id of a run directory, as its Jobs' `qed.so/run` label has it.
pub(super) fn run_of(dir: &Path) -> Option<String> {
    let claim = dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| n.starts_with("qed-run-") && n.len() <= 63)?
        .to_ascii_lowercase();
    Some(claim.trim_start_matches("qed-run-").to_string())
}

/// Forward `rx` to `log`, when there is one, while `job` runs, keeping up to `cap` bytes of it,
/// and return the job's result with what was kept; `None` when there was more.
pub(super) async fn teed<T>(
    log: Option<&tokio::sync::mpsc::Sender<Vec<u8>>>,
    mut rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    cap: usize,
    job: impl std::future::Future<Output = T>,
) -> (T, Option<Vec<u8>>) {
    let mut kept = Some(Vec::new());
    let forward = async {
        while let Some(chunk) = rx.recv().await {
            if let Some(k) = &mut kept {
                if k.len() + chunk.len() > cap {
                    kept = None;
                } else {
                    k.extend_from_slice(&chunk);
                }
            }
            // A receiver that is gone still lets the job run to its end.
            if let Some(log) = log {
                let _ = log.send(chunk).await;
            }
        }
    };
    let (out, ()) = tokio::join!(job, forward);
    (out, kept)
}
