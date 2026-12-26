//! Running steps as Kubernetes Jobs in `qed-verify` (`docs/verification.md`, "Kubernetes").
//!
//! The worker keeps each run's work directory and runs the pipeline as it does locally. Every step
//! is a Job of its own on the run's volume: the run's directory and the volume hold the same paths.
//! Before a step, a `collect` Job copies onto the volume what the worker changed under the paths
//! the step mounts; after it, another copies back what the step may have written. Both move one
//! archive through the staging bucket by pre-signed URLs that the worker makes for exactly those
//! objects, valid for minutes. No Job holds a credential, and the step's exit code comes from the
//! API server, never from the step.

pub mod adopt;
mod assignment_observation;
mod batch;
pub mod cluster;
pub(crate) mod early_reader_seed;
mod first_spread;
mod places;
mod prestage;
mod replay_memory;
pub mod spec;
mod stage_codec;
mod stage_timing;
pub mod staging;
mod strict_dependency;
mod terminal_poll;
mod timing;
mod warm_placement;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use object_store::signer::Method;
use qed_verify::collect::{Failure as CollectFailure, Index, Plan, PlanLimits};
use qed_verify::local::{self, Command, LOG_QUEUE_CHUNKS, Outcome, Prestage, Stage};
use qed_verify::pipeline::Executor;
use qed_verify::telemetry::{
    AdoptedAttempt, AdoptedFrom, AssignmentOverlapTiming, CanaryDisposition,
    KubernetesAttemptTiming, KubernetesStepTiming, KubernetesTimingError, ReplayMemoryCanaryTiming,
    StageArchiveSize, StagingPhase, WarmPlacementTiming,
};
use qed_verify::transfer::{self, Item, Limits};
use qed_verify::wire::{self, Codec};
use sha2::{Digest, Sha256};
use stage_timing::StageMeasurement;
use tokio::sync::mpsc::{Sender, channel};

pub use adopt::{Adopted, Fence, Journal, MemoryJournal, PgJournal, Registered};
pub use cluster::{Cluster, KeptJob, KubeCluster, Labelled, Quota, Ran, RunPod};
pub use spec::JobSettings;

pub use staging::{S3Staging, Staging};

use crate::config::{Blobs, Config};

/// The PriorityClass of verification pods unless `QED_VERIFY_PRIORITY_CLASS` names another. It
/// must be at or above the cluster autoscaler's expendable cutoff (-10 by default): a pod below it
/// never makes the autoscaler start a node, and the QED Lean pool starts at zero.
pub(crate) const DEFAULT_PRIORITY_CLASS: &str = "qed-verify";

/// What the executor knows of one run: its volume and the steps that use it.
struct Run {
    /// The run's id, as `qed.so/run` labels it.
    id: String,
    claim: String,
    /// Fixed before the run's first copy. Never selected by a sandbox or changed on retry.
    codec: Codec,
    /// Trusted optional scheduling hint, fixed for the run.
    warm_placement_canary: bool,
    first_placement_spread: bool,
    first_spread_submitted: AtomicBool,
    /// Trusted terminal polling policy fixed across steps and memory retries.
    fast_terminal_poll: bool,
    early_seed: Option<early_reader_seed::Seed>,
    /// Held only while the worker reads or changes what it knows of the volume, never for a
    /// step's Job: the run's steps may run at once (ADR 0024).
    volume: tokio::sync::Mutex<RunVolume>,
    /// One copy onto the volume at a time, so that two steps never copy the same file there.
    copying_in: tokio::sync::Mutex<()>,
    /// Each optional pair batch is checked once, before normal step path claims so no reader
    /// holds a conflicting claim while waiting for preparation. Initial and reader batches differ.
    prestage_checked: tokio::sync::Mutex<HashSet<Prestage>>,
    steps: places::Steps,
    placement: places::Placement,
    /// At most one batch pod of a group runs on its volume at a time (ADR 0046, threat model item
    /// 4): a member's free space is checked before it starts and after it ends, which holds only
    /// while no other submitted code writes the volume.
    batch_pod: tokio::sync::Mutex<()>,
    /// A batch pod of the run that may still run on its volume: the worker did not see it end (an
    /// error from the API server, its own wait ran out). It may run until its deadline, so no
    /// later batch pod of the run starts beside it, and their members run alone.
    batch_pod_lost: Mutex<Option<batch::LostPod>>,
    /// What the run kept of the worker that ran it before, when this worker took it up (ADR 0053).
    adoption: Option<adopt::Adoption>,
    /// The fence of the task the run was made for: once it no longer holds, the run changes
    /// nothing (ADR 0053, decision 10).
    fence: Option<Fence>,
}

/// What the executor knows of one run's volume.
struct RunVolume {
    /// What each path on the volume holds, as the worker last copied it there or back.
    on_volume: BTreeMap<String, Item>,
    /// `None` when `on_volume` says all the volume holds. In a run taken up from a stopped worker
    /// (ADR 0053), only what is at or under these paths: a copy onto any other path clears it
    /// first.
    known: Option<Vec<String>>,
    seq: u32,
    /// The node of the run's last Job whose node is known: where the volume is attached, and
    /// where the run's next Job should go.
    node: Option<String>,
    /// At most one optional Pod snapshot per run, even if its first Job never gets a node.
    first_warm_observed: bool,
}

/// A full-limit retry's deadline, recorded where its Job would actually be submitted.
struct RetrySubmission<'a> {
    deadline: Instant,
    remaining_secs: &'a mut Option<u64>,
}

struct JobPlacement<'a> {
    place: places::Place,
    retry: Option<RetrySubmission<'a>>,
    warm_evidence: &'a mut Option<WarmPlacementTiming>,
    assignment_evidence: &'a mut Option<AssignmentOverlapTiming>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct RunPolicy {
    fast_terminal_poll: bool,
    first_placement_spread: bool,
    early_seed: Option<early_reader_seed::Seed>,
}

pub struct KubeExecutor {
    /// Bare, single-use pods for checks of submitted exports. No volume or Job is made for them.
    pub(crate) kernel_pods: Arc<dyn crate::check_run::steps::PodCluster>,
    cluster: Arc<dyn Cluster>,
    staging: Arc<dyn Staging>,
    pub settings: JobSettings,
    runs: Arc<Mutex<HashMap<PathBuf, Arc<Run>>>>,
    assignments: Arc<assignment_observation::Tracker>,
    /// The journal of the runs' step attempts, when the worker adopts (ADR 0053).
    journal: Option<Arc<dyn Journal>>,
    /// How long a step Job stays after it ends when nobody deletes it: long enough for a worker
    /// that takes up its run to read how it ended.
    step_ttl: Duration,
    /// By run id: while this worker may change the run in the cluster. Each is a task's own,
    /// registered until that task drops its [`adopt::Registered`].
    fences: Arc<Mutex<HashMap<String, Fence>>>,
    /// Runs taken up and not started yet, by directory.
    pending: Arc<Mutex<HashMap<PathBuf, adopt::Pending>>>,
    /// Ready sandboxes for steps whose command carries a slot plan (ADR 0055); `None` while
    /// `QED_SLOT_ENVIRONMENTS` or `QED_SLOT_SHARE` leave slots off.
    slots: Option<Arc<crate::slots::Slots>>,
    /// The claim each run's job is held under, by run id, for its slot leases.
    claims: Arc<Mutex<HashMap<String, qed_core::db::slot_leases::Claim>>>,
}

/// A run's claim registered for its slot leases ([`KubeExecutor::slot_claim`]); dropping it
/// forgets the claim, and the run's later steps run as Jobs.
#[must_use = "the claim is registered only while this lives"]
pub struct SlotClaimRegistration {
    claims: Arc<Mutex<HashMap<String, qed_core::db::slot_leases::Claim>>>,
    run: Option<String>,
}

impl Drop for SlotClaimRegistration {
    fn drop(&mut self) {
        if let Some(run) = &self.run {
            self.claims
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(run);
        }
    }
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl KubeExecutor {
    pub async fn new(config: &Config) -> anyhow::Result<KubeExecutor> {
        anyhow::ensure!(
            !config.verify_image.is_empty(),
            "QED_VERIFY_IMAGE must name the verify image by digest"
        );
        let Blobs::S3 {
            staging_bucket,
            region,
            endpoint,
            ..
        } = &config.blobs
        else {
            anyhow::bail!("the kube executor requires S3 storage; set QED_ARTIFACTS_BUCKET");
        };
        let staging = Arc::new(S3Staging::new(staging_bucket, region, endpoint.as_deref())?);
        let pool = var("QED_VERIFY_POOL").unwrap_or_else(|| "sciencehub.sh/pool=qed-lean".into());
        let (k, v) = pool
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("QED_VERIFY_POOL is <label>=<value>"))?;
        let step_memory = var("QED_STEP_MEMORY").unwrap_or_else(|| "14Gi".into());
        let settings = JobSettings {
            namespace: config.namespace.clone(),
            image: config.verify_image.clone(),
            environment_images: config.environment_images.clone(),
            runtime_class: config.runtime_class.clone(),
            pool: (k.into(), v.into()),
            priority_class: Some(
                var("QED_VERIFY_PRIORITY_CLASS").unwrap_or_else(|| DEFAULT_PRIORITY_CLASS.into()),
            ),
            work_root: config.work_root.clone(),
            volume_size: var("QED_VERIFY_VOLUME_SIZE").unwrap_or_else(|| "20Gi".into()),
            storage_class: var("QED_VERIFY_STORAGE_CLASS"),
            step_memory: step_memory.clone(),
            step_memory_min: var("QED_STEP_MEMORY_MIN").unwrap_or_else(|| "1Gi".into()),
            step_cpu: var("QED_STEP_CPU").unwrap_or_else(|| "1".into()),
            run_steps: var("QED_RUN_STEPS")
                .map(|v| v.parse())
                .transpose()?
                .unwrap_or(1),
            run_memory: var("QED_RUN_MEMORY").unwrap_or(step_memory),
            ttl_after_finished: Duration::from_secs(600),
            collect_timeout: Duration::from_secs(900),
            max_output_bytes: var("QED_VERIFY_MAX_OUTPUT_BYTES")
                .map(|v| v.parse())
                .transpose()?
                .unwrap_or(4 << 30),
            chunk_bytes: 64 << 20,
            stage_codec: match var("QED_STAGE_CODEC").as_deref().unwrap_or("raw") {
                "raw" => Codec::Raw,
                "gzip1" => Codec::Gzip1,
                _ => anyhow::bail!("QED_STAGE_CODEC must be raw or gzip1"),
            },
            stage_codec_canary: config.stage_codec_canary,
            warm_library: config.warm_library(),
            pull_secret: var("QED_VERIFY_PULL_SECRET"),
            batch_step: config.pair_groups.step,
        };
        if config.replay_memory_canary {
            anyhow::ensure!(
                spec::memory_bytes(&settings.step_memory)? == local::REPLAY_MEMORY_FULL_BYTES
                    && spec::memory_bytes(&settings.step_memory_min)?
                        <= local::REPLAY_MEMORY_CANARY_BYTES,
                "QED_REPLAY_MEMORY_CANARY requires a 10Gi full limit and a minimum at most 5Gi"
            );
        }
        let client = kube::Client::try_default().await?;
        let cluster =
            Arc::new(KubeCluster::new(client, &settings.namespace).with_verifier(&settings.image));
        let mut executor = KubeExecutor::with(cluster.clone(), staging, settings)?;
        executor.kernel_pods = cluster;
        Ok(executor)
    }

    pub fn with(
        cluster: Arc<dyn Cluster>,
        staging: Arc<dyn Staging>,
        settings: JobSettings,
    ) -> anyhow::Result<KubeExecutor> {
        // A step's scratch emptyDir is at /tmp; the run's mounts must not be inside it.
        anyhow::ensure!(
            !settings.work_root.starts_with("/tmp"),
            "QED_WORK_ROOT must not be under /tmp with the kube executor; use a volume of its own"
        );
        anyhow::ensure!(
            settings.work_root.is_absolute(),
            "QED_WORK_ROOT must be absolute"
        );
        // A plan holds one pre-signed URL per chunk and is at most 1 MiB.
        anyhow::ensure!(
            settings.chunk_bytes > 0
                && settings.max_output_bytes.div_ceil(settings.chunk_bytes) < 1024,
            "QED_VERIFY_MAX_OUTPUT_BYTES needs fewer than 1,024 chunks of {} bytes",
            settings.chunk_bytes
        );
        for (name, value) in [
            ("QED_STEP_MEMORY", &settings.step_memory),
            ("QED_STEP_MEMORY_MIN", &settings.step_memory_min),
            ("QED_RUN_MEMORY", &settings.run_memory),
        ] {
            spec::memory_bytes(value).map_err(|e| anyhow::anyhow!("{name} is {value:?}: {e}"))?;
        }
        anyhow::ensure!(
            (1..=64).contains(&settings.run_steps),
            "QED_RUN_STEPS is {}; use 1 to 64 steps of one run at once",
            settings.run_steps
        );
        anyhow::ensure!(
            spec::memory_bytes(&settings.run_memory)? >= spec::memory_bytes(&settings.step_memory)?,
            "QED_RUN_MEMORY ({}) is less than QED_STEP_MEMORY ({}), which one step may request",
            settings.run_memory,
            settings.step_memory
        );
        stage_codec::choose(settings.stage_codec, settings.stage_codec_canary, false)?;
        // What a run needs is measured against the quotas every few seconds.
        spec::run_need(&settings)?;
        // Refused at start-up, where the error names the setting; later a bad name would show only
        // as faulted steps.
        if let Some(name) = &settings.pull_secret {
            anyhow::ensure!(
                spec::is_secret_name(name),
                "QED_VERIFY_PULL_SECRET is {name:?}, which is not a Kubernetes Secret name. Use \
                 at most 253 lowercase letters, digits, '-' and '.', with a letter or digit at \
                 each end and on each side of every '.', or leave it unset when the verifier \
                 image is public"
            );
        }
        let step_ttl = settings.ttl_after_finished;
        Ok(KubeExecutor {
            kernel_pods: Arc::new(crate::check_run::steps::NoPods),
            cluster,
            staging,
            settings,
            runs: Arc::default(),
            assignments: Arc::default(),
            journal: None,
            step_ttl,
            fences: Arc::default(),
            pending: Arc::default(),
            slots: None,
            claims: Arc::default(),
        })
    }

    /// Serve steps whose command carries a slot plan in `slots`' ready sandboxes, for the runs
    /// [`crate::slots::Settings::chosen`] picks.
    pub fn with_slots(mut self, slots: Arc<crate::slots::Slots>) -> Self {
        self.slots = Some(slots);
        self
    }

    pub(crate) fn verifier_denied(&self) -> bool {
        self.cluster.verifier_denied()
    }

    pub(crate) fn verifier_paused(&self) -> bool {
        self.cluster.verifier_paused()
    }

    /// The slots, when they are on.
    pub fn slots(&self) -> Option<&Arc<crate::slots::Slots>> {
        self.slots.as_ref()
    }

    /// Register the claim the run in `dir` is held under, for its steps' slot leases, while the
    /// registration this returns lives. Without one, a run's steps run as Jobs.
    pub fn slot_claim(
        &self,
        dir: &Path,
        claim: qed_core::db::slot_leases::Claim,
    ) -> SlotClaimRegistration {
        let run = self.slots.as_ref().and(adopt::run_of(dir));
        if let Some(id) = &run {
            self.claims
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), claim);
        }
        SlotClaimRegistration {
            claims: self.claims.clone(),
            run,
        }
    }

    /// Run `cmd` in a slot when it carries a plan, its run is chosen, and a slot is ready. `None`
    /// when nothing was tried; the reason when a slot was leased and could not serve. Either way
    /// the step then runs as a Job.
    async fn try_slot(
        &self,
        cmd: &Command,
        log: &Sender<Vec<u8>>,
    ) -> Option<Result<Outcome, String>> {
        let slots = self.slots.as_ref()?;
        let plan = cmd.slot.as_ref()?;
        // Only a step that writes nothing: a slot has no volume. Nor one that asks for more
        // memory than a slot has (an advisory kernel's export memory, ADR 0024).
        if !cmd.rw.is_empty()
            || cmd.stdout_to.is_some()
            || cmd.network
            || !slots.settings.holds_memory(cmd.memory)
        {
            return None;
        }
        let dir = spec::run_dir(&self.settings.work_root, cmd)?;
        let run = adopt::run_of(&dir)?;
        if !slots.settings.chosen(&plan.environment, &run) {
            return None;
        }
        let claim = self
            .claims
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&run)
            .cloned()?;
        let fence = self
            .fences
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&run)
            .cloned();
        let claim = crate::slots::SlotClaim { claim, fence };
        match slots.run(&claim, plan).await {
            Ok(served) => {
                crate::slots::metrics::path("slot");
                for chunk in served.log.chunks(64 << 10) {
                    let _ = log.send(chunk.to_vec()).await;
                }
                Some(Ok(Outcome {
                    exit_code: served.exit_code,
                    signal: served.signal,
                    wall_ms: served.wall_ms,
                    cpu_ms: served.cpu_ms,
                    log_incomplete: served.log_truncated,
                    slot: Some(served.placement),
                    ..Outcome::default()
                }))
            }
            Err(crate::slots::Unserved::NotTried(_)) => {
                crate::slots::metrics::path("job");
                None
            }
            Err(crate::slots::Unserved::Fault(why)) => {
                crate::slots::metrics::path("job");
                Some(Err(why))
            }
        }
    }

    /// Used only after the worker selects trusted exact-pair policies.
    pub(crate) fn run_policy(
        &self,
        fast_terminal_poll: bool,
        early_seed: Option<early_reader_seed::Seed>,
        first_placement_spread: bool,
    ) -> RunPolicyExecutor<'_> {
        RunPolicyExecutor {
            inner: self,
            policy: RunPolicy {
                fast_terminal_poll,
                early_seed,
                first_placement_spread,
            },
        }
    }

    #[cfg(test)]
    fn fast_terminal_poll(&self) -> RunPolicyExecutor<'_> {
        self.run_policy(true, None, false)
    }

    fn staging_dir(&self) -> PathBuf {
        self.settings.work_root.join(".qed-staging")
    }

    async fn volume_of(
        &self,
        dir: &Path,
        codec: Codec,
        warm_placement_canary: bool,
        policy: &RunPolicy,
    ) -> anyhow::Result<Arc<Run>> {
        if let Some(v) = self.runs.lock().unwrap_or_else(|e| e.into_inner()).get(dir) {
            // Only the task that registered the run's fence uses what was made under it, and only
            // while that fence holds (ADR 0053, decision 10).
            anyhow::ensure!(
                adopt::made_under(v.fence.as_ref(), self.fence_of(&v.id).as_ref()),
                "the run in {} is another task's",
                dir.display()
            );
            v.fenced()?;
            stage_codec::check_fixed(v.codec, codec)?;
            anyhow::ensure!(
                v.first_placement_spread == policy.first_placement_spread,
                "first placement spread policy cannot change during a run"
            );
            anyhow::ensure!(
                v.fast_terminal_poll == policy.fast_terminal_poll,
                "terminal polling policy cannot change during a run"
            );
            anyhow::ensure!(
                v.early_seed == policy.early_seed,
                "reader seed policy cannot change during a run"
            );
            return Ok(v.clone());
        }
        let claim = dir
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| n.starts_with("qed-run-") && n.len() <= 63)
            .ok_or_else(|| anyhow::anyhow!("{} is not a run directory", dir.display()))?
            .to_ascii_lowercase();
        let run = claim.trim_start_matches("qed-run-").to_string();
        let registered = self.fence_of(&run);
        if let Some(f) = &registered {
            f.check(&run)?;
        }
        self.cluster
            .create_volume(&spec::volume(&self.settings, &claim, &run)?)
            .await?;
        let run_memory = spec::memory_bytes(&self.settings.run_memory)?;
        // Two first steps of a run at once both get the one that went in first, which alone takes
        // what `adopt` found of the run. Check the winning codec too; a concurrent mismatch may
        // not stage anything on this volume.
        let (run, made) = {
            let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
            match runs.get(dir) {
                Some(v) => {
                    anyhow::ensure!(
                        adopt::made_under(v.fence.as_ref(), registered.as_ref()),
                        "the run in {} is another task's",
                        dir.display()
                    );
                    (v.clone(), false)
                }
                None => {
                    // The run keeps the fence its task registered; what was taken up of it is the
                    // run's only when that task took it up.
                    let pending = {
                        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(p) = pending.get(dir) {
                            anyhow::ensure!(
                                adopt::made_under(p.fence.as_ref(), registered.as_ref()),
                                "the run in {} is another task's",
                                dir.display()
                            );
                        }
                        pending.remove(dir)
                    };
                    let fence = registered.clone();
                    let v = Arc::new(Run {
                        id: run,
                        claim,
                        codec,
                        warm_placement_canary: warm_placement_canary
                            && self.settings.warm_library.is_some(),
                        first_placement_spread: policy.first_placement_spread,
                        first_spread_submitted: AtomicBool::new(false),
                        fast_terminal_poll: policy.fast_terminal_poll,
                        early_seed: policy.early_seed.clone(),
                        volume: tokio::sync::Mutex::new(RunVolume {
                            on_volume: BTreeMap::new(),
                            known: pending.as_ref().map(|_| Vec::new()),
                            // Each worker that takes up the run numbers its Jobs and staged files
                            // from a base of its own.
                            seq: pending
                                .as_ref()
                                .map_or(0, |p| p.generation.saturating_mul(1_000_000)),
                            node: None,
                            first_warm_observed: false,
                        }),
                        copying_in: tokio::sync::Mutex::new(()),
                        prestage_checked: tokio::sync::Mutex::new(HashSet::new()),
                        steps: places::Steps::new(run_memory),
                        placement: places::Placement::default(),
                        batch_pod: tokio::sync::Mutex::new(()),
                        batch_pod_lost: Mutex::new(None),
                        adoption: pending.map(|p| adopt::Adoption {
                            orphans: Mutex::new(p.orphans),
                        }),
                        fence,
                    });
                    runs.insert(dir.to_path_buf(), v.clone());
                    self.assignments.register(&v.id);
                    (v, true)
                }
            }
        };
        if made {
            self.hold_orphans(&run).await?;
        }
        stage_codec::check_fixed(run.codec, codec)?;
        anyhow::ensure!(
            run.first_placement_spread == policy.first_placement_spread,
            "first placement spread policy cannot change during a run"
        );
        anyhow::ensure!(
            run.fast_terminal_poll == policy.fast_terminal_poll,
            "terminal polling policy cannot change during a run"
        );
        anyhow::ensure!(
            run.early_seed == policy.early_seed,
            "reader seed policy cannot change during a run"
        );
        Ok(run)
    }

    /// The query is optional and has one small, total timeout. No node API or new permissions.
    /// Do not wait for another run's volume lock, or confuse a partial assignment with idle.
    async fn warm_snapshot(&self, run: &Run) -> Option<warm_placement::Snapshot> {
        let (id, image) = self.settings.warm_library.as_ref()?;
        if self.settings.environment_images.get(id) != Some(image) {
            return None;
        }
        let pods = tokio::time::timeout(Duration::from_secs(1), self.cluster.placement_pods())
            .await
            .ok()?
            .ok()??;
        if pods.len() > 128 {
            return None;
        }
        let others: Vec<_> = self
            .runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|r| r.id != run.id)
            .cloned()
            .collect();
        let mut assigned = Vec::new();
        let mut complete = true;
        for other in others {
            if let Ok(volume) = other.volume.try_lock() {
                assigned.push((other.id.clone(), volume.node.clone()));
            } else {
                complete = false;
            }
        }
        Some(warm_placement::observe(
            &pods,
            &self.settings,
            (id, image),
            &run.id,
            assigned,
            complete,
        ))
    }

    /// Run `job` for `run`: on the node of the run's live pods while it has any, and otherwise
    /// preferring the node of its last Job whose node is known. Remember where it ran.
    async fn run_on_volume(
        &self,
        run: &Run,
        job: k8s_openapi::api::batch::v1::Job,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        timing: &mut KubernetesAttemptTiming,
        retry_deadline: Option<Instant>,
    ) -> anyhow::Result<Outcome> {
        self.run_ended_on_volume(run, job, wait, log, timing, retry_deadline)
            .await
            .map(|(outcome, _)| outcome)
    }

    /// [`Self::run_on_volume`], with how its pod ended as the API server said
    /// ([`cluster::ended_status`]).
    async fn run_ended_on_volume(
        &self,
        run: &Run,
        job: k8s_openapi::api::batch::v1::Job,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        timing: &mut KubernetesAttemptTiming,
        retry_deadline: Option<Instant>,
    ) -> anyhow::Result<(Outcome, Option<k8s_openapi::api::core::v1::PodStatus>)> {
        let start = Instant::now();
        let (place, _live) = run.placement.enter().await;
        timing.placement_wait_ms = Some(elapsed_ms(start));
        let start = Instant::now();
        let retry = retry_deadline.map(|deadline| RetrySubmission {
            deadline,
            remaining_secs: &mut timing.full_retry_timeout_remaining_secs,
        });
        let result = self
            .run_placed(
                run,
                job,
                wait,
                log,
                JobPlacement {
                    place,
                    retry,
                    warm_evidence: &mut timing.first_warm_placement,
                    assignment_evidence: &mut timing.assignment_overlap,
                },
            )
            .await;
        // An expired retry never submitted a Job. Keep the other attempt phases and the final
        // budget, without claiming a Job interval or process status.
        if timing
            .full_retry_timeout_remaining_secs
            .is_none_or(|secs| secs >= spec::MIN_POD_DEADLINE.as_secs())
        {
            timing.job_elapsed_ms = Some(elapsed_ms(start));
        }
        result
    }

    /// Run a Job for which the caller already holds a placement guard.
    async fn run_placed(
        &self,
        run: &Run,
        mut job: k8s_openapi::api::batch::v1::Job,
        mut wait: Duration,
        log: &Sender<Vec<u8>>,
        placement: JobPlacement<'_>,
    ) -> anyhow::Result<(Outcome, Option<k8s_openapi::api::core::v1::PodStatus>)> {
        let JobPlacement {
            place,
            retry,
            warm_evidence,
            assignment_evidence,
        } = placement;
        let mut warm_snapshot = None;
        let mut spread_first = false;
        match &place {
            places::Place::Required(node) => spec::require_node(&mut job, node),
            places::Place::Free => {
                let (node, observe) = {
                    let mut volume = run.volume.lock().await;
                    let observe = run.warm_placement_canary
                        && volume.node.is_none()
                        && !volume.first_warm_observed;
                    if observe {
                        volume.first_warm_observed = true;
                    }
                    (volume.node.clone(), observe)
                };
                spread_first = run.first_placement_spread
                    && node.is_none()
                    && !run.first_spread_submitted.load(Ordering::Relaxed);
                if let Some(node) = node {
                    spec::prefer_node(&mut job, &node);
                } else if observe {
                    // The first Job may be a collect Job. Preserve the observation on the
                    // attempt that actually submitted it. An unavailable observation is null.
                    *warm_evidence = Some(WarmPlacementTiming::default());
                    if let Some(snapshot) = self.warm_snapshot(run).await {
                        spec::prefer_nodes(&mut job, &snapshot.preferred());
                        *warm_evidence = Some(snapshot.evidence(None));
                        warm_snapshot = Some(snapshot);
                    }
                }
            }
        }
        if run.first_placement_spread {
            first_spread::apply(&mut job, &run.id, spread_first)?;
        }
        // Where this pod goes decides where the run's other pods go while it is live. One step at
        // a time leaves no other pod to place.
        let mut placed = place != places::Place::Free || self.settings.run_steps == 1;
        let name = job.metadata.name.clone().unwrap_or_default();
        // Check after placement, the final volume lock and any optional warm snapshot,
        // immediately before submission.
        if let Some(retry) = retry {
            let remaining = Duration::from_secs(
                retry
                    .deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs(),
            );
            *retry.remaining_secs = Some(remaining.as_secs());
            if remaining < spec::MIN_POD_DEADLINE {
                return Ok((fault("the counted replay's full-limit retry has insufficient enforceable time remaining".into()), None));
            }
            let job_spec = job
                .spec
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("the retry Job has no spec"))?;
            let pod = job_spec
                .template
                .spec
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("the retry Job has no pod spec"))?;
            let seconds = i64::try_from(remaining.as_secs())?;
            let job_seconds = i64::try_from(spec::job_deadline(remaining).as_secs())?;
            pod.active_deadline_seconds = Some(
                pod.active_deadline_seconds
                    .map_or(seconds, |old| old.min(seconds)),
            );
            job_spec.active_deadline_seconds = Some(
                job_spec
                    .active_deadline_seconds
                    .map_or(job_seconds, |old| old.min(job_seconds)),
            );
            wait = wait.min(remaining.saturating_add(Duration::from_secs(900)));
        }
        if spread_first {
            // The placement guard serializes unknown first Jobs. Do not spend this attempt
            // before the retry budget check, or reapply it after a gap or missing readback.
            run.first_spread_submitted.store(true, Ordering::Relaxed);
        }
        // Observations never change the placement or the result of a Job. Use the readbacks we
        // already make, including the late readback when a Job ended before polling saw a node.
        let observed_from = Instant::now();
        let mut assignment = self.assignments.begin(&run.id);
        let mut observed = AssignmentOverlapTiming::default();
        run.fenced()?;
        // A step Job with an identity stays until its attempt is journaled (ADR 0053).
        let keep = job
            .metadata
            .annotations
            .as_ref()
            .is_some_and(|a| a.contains_key(adopt::IDENTITY));
        let running = async {
            if keep {
                self.cluster
                    .run_kept_job(&job, wait, log, run.fast_terminal_poll)
                    .await
            } else {
                self.cluster
                    .run_job(&job, wait, log, run.fast_terminal_poll)
                    .await
            }
        };
        tokio::pin!(running);
        let ran = loop {
            tokio::select! {
                ran = &mut running => break ran,
                () = tokio::time::sleep(Duration::from_millis(250)), if !placed => {
                    if let Ok(Some(node)) = self.cluster.node_of(&name, None).await {
                        run.placement.placed(&node);
                        observed.early = Some(assignment.early(&node, elapsed_ms(observed_from)));
                        if let Some(snapshot) = &warm_snapshot {
                            *warm_evidence = Some(snapshot.evidence(Some(&node)));
                        }
                        placed = true;
                    }
                }
            }
        };
        observed.terminal = Some(assignment.terminal(
            ran.as_ref().ok().and_then(|r| r.node.as_deref()),
            elapsed_ms(observed_from),
        ));
        *assignment_evidence = Some(observed);
        let ran = ran?;
        if let Some(node) = ran.node {
            if let Some(snapshot) = &warm_snapshot {
                *warm_evidence = Some(snapshot.evidence(Some(&node)));
            }
            run.volume.lock().await.node = Some(node);
        }
        Ok((ran.outcome, ran.ended))
    }

    /// Run a `collect` Job with `plan`. Returns what failed and the end of its log when it did not
    /// succeed.
    async fn collect(
        &self,
        run: &Run,
        name: &str,
        plan: &Plan,
        placement: (places::Place, places::Entered<'_>),
        warm_evidence: &mut Option<WarmPlacementTiming>,
        measurement: &mut StageMeasurement,
    ) -> anyhow::Result<Result<(), NotCopied>> {
        let (place, _live) = placement;
        let bytes = serde_json::to_vec(plan)?;
        let sha = hex::encode(Sha256::digest(&bytes));
        let key = format!("{}/{name}.plan", run.id);
        self.staging.put_bytes(&key, bytes).await?;
        let url = self
            .staging
            .url(Method::GET, &key, self.settings.collect_url_ttl())
            .await?;
        let job = spec::collect_job(&self.settings, name, &run.id, &run.claim, &url, &sha)?;
        let (tx, mut rx) = channel(LOG_QUEUE_CHUNKS);
        let wait = spec::job_deadline(self.settings.collect_timeout);
        let mut assignment_evidence = None;
        let assignment = &mut assignment_evidence;
        let run = async move {
            self.run_placed(
                run,
                job,
                wait,
                &tx,
                JobPlacement {
                    place,
                    retry: None,
                    warm_evidence,
                    assignment_evidence: assignment,
                },
            )
            .await
            .map(|(outcome, _)| outcome)
        };
        const COLLECT_LOG_CAP: usize = 64 << 10;
        let mut tail = VecDeque::new();
        let mut clipped = false;
        let drain = async {
            while let Some(chunk) = rx.recv().await {
                let keep = chunk.len().min(COLLECT_LOG_CAP);
                let remove = (tail.len() + keep).saturating_sub(COLLECT_LOG_CAP);
                clipped |= keep < chunk.len() || remove > 0;
                tail.drain(..remove);
                tail.extend(&chunk[chunk.len() - keep..]);
            }
        };
        let started = Instant::now();
        let (outcome, ()) = tokio::join!(run, drain);
        measurement.collected(started, outcome.as_ref().ok(), assignment_evidence);
        let o = outcome?;
        if o.ok() {
            return Ok(Ok(()));
        }
        let bytes = tail.make_contiguous();
        // An incomplete leading line could start inside a signed URL. Redact only full lines.
        let bytes = if clipped {
            bytes
                .iter()
                .position(|&b| b == b'\n')
                .map_or(&[][..], |newline| &bytes[newline + 1..])
        } else {
            &*bytes
        };
        let tail: String = String::from_utf8_lossy(bytes)
            .lines()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" / ");
        let why = match (o.timed_out, &o.sandbox_error, o.exit_code) {
            (true, ..) => "it did not finish in time".to_string(),
            (_, Some(e), _) => without_query_strings(e),
            (_, _, c) => format!("exit {c:?}: {}", without_query_strings(&tail)),
        };
        // Only the collector's own exit code says what failed; its log is the step's to shape.
        let failure = match (o.timed_out, &o.sandbox_error, o.exit_code) {
            (false, None, Some(code)) => CollectFailure::of_exit_code(code),
            _ => None,
        };
        let cause = match failure {
            Some(CollectFailure::Transfer) => StagingCause::Storage,
            Some(CollectFailure::Refused) => StagingCause::Outputs,
            Some(CollectFailure::Volume) => StagingCause::Volume,
            None => StagingCause::Collector,
        };
        Ok(Err(NotCopied { cause, why }))
    }

    fn limits(&self, max_file_bytes: u64) -> PlanLimits {
        PlanLimits {
            max_file_bytes: if max_file_bytes == 0 {
                self.settings.max_output_bytes
            } else {
                max_file_bytes.min(self.settings.max_output_bytes)
            },
            max_total_bytes: self.settings.max_output_bytes,
            max_entries: Limits::default().max_entries,
        }
    }

    /// Prepare a fixed pair batch before either step takes its own path claims. No mount or claim
    /// persists from the batch. Each step still compares its own mounts before running.
    async fn prestage(
        &self,
        dir: &Path,
        run: &Run,
        preparation: Prestage,
        warm_evidence: &mut Option<WarmPlacementTiming>,
        measurement: &mut StageMeasurement,
    ) -> anyhow::Result<Result<Option<StageArchiveSize>, NotCopied>> {
        let start = Instant::now();
        let mut checked = run.prestage_checked.lock().await;
        measurement.copy_wait(start);
        if checked.contains(&preparation) {
            return Ok(Ok(None));
        }
        let (reads, fresh_dirs): (&[&str], &[&str]) = match preparation {
            Prestage::PairStart => (
                &["sealed/challenge", "in/solution"],
                &["build/solution", "exports/describe-challenge"],
            ),
            // Both readers require the common exports root. Merge its missing parent metadata
            // with the private configs when the exported content is already on the volume.
            // Each reader still checks and copies its ordinary mounts before dispatch.
            Prestage::PairExportReaders => (prestage::READER_ROOTS, &[]),
        };
        let reads: Vec<String> = reads.iter().copied().map(String::from).collect();
        let fresh_dirs: Vec<String> = fresh_dirs.iter().copied().map(String::from).collect();
        let paths: Vec<String> = reads.iter().chain(&fresh_dirs).cloned().collect();
        for path in &paths {
            transfer::check_rel(path)?;
        }
        // Read claims keep other steps from writing the inputs, and write claims keep any step
        // from using the prospective output directories while the batch prepares them.
        let seed = (preparation == Prestage::PairStart)
            .then_some(run.early_seed.as_ref())
            .flatten();
        let mut claim_reads = reads;
        let mut claim_writes = fresh_dirs.clone();
        if seed.is_some() {
            // Only metadata for the existing export parent and the two unused reader roots.
            // These claims do not change either initial step's mounts or ordinary copy paths.
            claim_reads.push("exports".into());
            claim_writes.extend(["scratch".into(), "comparator".into()]);
        }
        let start = Instant::now();
        let claimed = run.steps.claim(claim_reads, claim_writes).await;
        measurement.copy_wait(start);
        let seq = {
            let mut vol = run.volume.lock().await;
            vol.seq += 1;
            vol.seq
        };
        let result = self
            .stage_in(
                dir,
                run,
                &claimed,
                seq,
                &paths,
                &fresh_dirs,
                preparation == Prestage::PairExportReaders,
                false,
                seed,
                warm_evidence,
                measurement,
            )
            .await?;
        if result.is_ok() {
            checked.insert(preparation);
        }
        Ok(result)
    }

    /// Copy onto the volume what differs under `paths` between the run's directory and the volume.
    /// Waits while a running step of the run reads a path the copy would change. A batch with
    /// nonempty `fresh_dirs` skips the whole extra copy if any of those directories is no longer
    /// fresh and empty, leaving normal copies of individual step mounts to do the work.
    #[allow(clippy::too_many_arguments)]
    async fn stage_in(
        &self,
        dir: &Path,
        run: &Run,
        claimed: &places::Claimed<'_>,
        seq: u32,
        paths: &[String],
        fresh_dirs: &[String],
        reader_batch: bool,
        source_export_prestage: bool,
        seed: Option<&early_reader_seed::Seed>,
        warm_evidence: &mut Option<WarmPlacementTiming>,
        measurement: &mut StageMeasurement,
    ) -> anyhow::Result<Result<Option<StageArchiveSize>, NotCopied>> {
        let (_turn, send, removed, additions, cleared) = loop {
            let released = run.steps.released();
            tokio::pin!(released);
            released.as_mut().enable();
            let start = Instant::now();
            let turn = run.copying_in.lock().await;
            measurement.copy_wait(start);
            let snapshot = if reader_batch {
                prestage::reader_snapshot(dir, paths)
            } else {
                prestage::snapshot(dir, paths, fresh_dirs)?
            };
            let Some(now) = snapshot else {
                return Ok(Ok(None));
            };
            let (send, removed, additions, cleared) = {
                let vol = run.volume.lock().await;
                if !prestage::can_prepare(&now, &vol.on_volume, fresh_dirs) {
                    return Ok(Ok(None));
                }
                // In a run taken up from a stopped worker, a path whose contents the worker does
                // not know is cleared and copied whole (ADR 0053, decision 7).
                let cleared: Vec<String> = match &vol.known {
                    None => Vec::new(),
                    Some(known) => paths
                        .iter()
                        .filter(|p| !known.iter().any(|k| within(p, k)))
                        .cloned()
                        .collect(),
                };
                let on_volume = if cleared.is_empty() {
                    std::borrow::Cow::Borrowed(&vol.on_volume)
                } else {
                    std::borrow::Cow::Owned(
                        vol.on_volume
                            .iter()
                            .filter(|(k, _)| !cleared.iter().any(|c| within(k, c)))
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect(),
                    )
                };
                let (mut send, removed) = if reader_batch {
                    prestage::reader_diff(&now, &on_volume, paths)
                } else {
                    transfer::diff(&now, &on_volume, paths)
                };
                // Never start a separate copy for the optional directory metadata or consume
                // the remaining archive entry allowance of the ordinary copy.
                if source_export_prestage
                    && (!send.is_empty() || !removed.is_empty())
                    && (send.len() + removed.len() + 2) as u64 <= Limits::default().max_entries
                    && let Some(dirs) = prestage::source_export_dirs(dir, &on_volume)
                {
                    send.extend(dirs);
                }
                let additions = seed.and_then(|s| s.additions(dir, &on_volume));
                (send, removed, additions, cleared)
            };
            let changed: Vec<String> = send
                .keys()
                .chain(&removed)
                .chain(&cleared)
                .chain(additions.iter().flat_map(|items| items.keys()))
                .cloned()
                .collect();
            if !run.steps.read_while_running(&changed, claimed) {
                break (turn, send, removed, additions, cleared);
            }
            drop(turn);
            let start = Instant::now();
            if run.steps.held_by_orphans(&changed) {
                // A step Job a stopped worker left reads one of them: ask now and then whether its
                // pod ended (ADR 0053, decision 8).
                tokio::select! {
                    () = released.as_mut() => {}
                    () = tokio::time::sleep(adopt::ORPHAN_POLL) => self.release_ended(run).await,
                }
            } else {
                released.await;
            }
            measurement.copy_wait(start);
        };
        if send.is_empty() && removed.is_empty() && cleared.is_empty() && additions.is_none() {
            return Ok(Ok(None));
        }
        let name = format!("qed-{}-{seq:04}-in", short(&run.id));
        std::fs::create_dir_all(self.staging_dir())?;
        // The private overlay can fail before any collector is attempted. In that case the
        // ordinary archive source and paths are unchanged. No prediction enters the workdir.
        let overlay = seed.zip(additions.as_ref()).and_then(|(seed, additions)| {
            early_reader_seed::Overlay::new(
                dir,
                &self.staging_dir(),
                &send,
                &removed,
                seed,
                additions,
            )
        });
        let (archive_root, archive_items) = match &overlay {
            Some(overlay) => (overlay.root(), &overlay.items),
            None => (dir, &send),
        };
        if archive_items.is_empty() && removed.is_empty() && cleared.is_empty() {
            return Ok(Ok(None));
        }
        let mut local = tempfile::NamedTempFile::new_in(self.staging_dir())?;
        let limits = Limits {
            max_file_bytes: u64::MAX,
            max_total_bytes: u64::MAX,
            max_entries: Limits::default().max_entries,
        };
        // Inputs have no new project-size cap; the signed plan names both exact lengths.
        let codec = run.codec;
        let digest = wire::pack(
            std::io::BufWriter::new(local.as_file_mut()),
            codec,
            u64::MAX,
            u64::MAX,
            |mut w| {
                transfer::write_archive_clearing(
                    archive_root,
                    &cleared,
                    archive_items,
                    &removed,
                    &limits,
                    &mut w,
                )?;
                Ok(())
            },
        )?;
        // A linked ordinary source must still be the same file in the logical run. Drop the
        // private input tree before upload; the collector sees only the checked archive.
        let send = match overlay {
            Some(overlay) => overlay.finish(dir, &send)?,
            None => send,
        };
        let size = digest.raw.size;
        let wire_size = digest.wire_digest(codec, u64::MAX)?.size;
        let key = format!("{}/{name}.archive", run.id);
        self.staging.put_file(&key, local.path()).await?;
        drop(local);
        // All URLs in the plan must have their full validity when the Job is submitted.
        let start = Instant::now();
        let placement = run.placement.enter().await;
        measurement.placement_wait(start);
        let plan = Plan::In {
            archive_url: self
                .staging
                .url(Method::GET, &key, self.settings.collect_url_ttl())
                .await?,
            archive_sha256: digest.raw.sha256,
            archive_size: size,
            codec,
            wire: digest.wire,
            limits: PlanLimits {
                max_file_bytes: size,
                max_total_bytes: size,
                max_entries: limits.max_entries,
            },
        };
        let r = self
            .collect(run, &name, &plan, placement, warm_evidence, measurement)
            .await?;
        if r.is_ok() {
            let mut vol = run.volume.lock().await;
            vol.on_volume.retain(|k, _| {
                !removed
                    .iter()
                    .chain(&cleared)
                    .any(|r| k == r || k.starts_with(&format!("{r}/")))
            });
            vol.on_volume.extend(send);
            if let Some(known) = &mut vol.known {
                known.extend(cleared);
            }
        }
        Ok(r.map(|()| {
            Some(StageArchiveSize {
                codec,
                raw_bytes: size,
                wire_bytes: wire_size,
            })
        }))
    }

    /// Copy back into the run's directory what the step left under `paths`, after moving its
    /// standard output to `place`. Returns the archive's size and the paths of the FIFOs, sockets
    /// and devices the step left, which are listed and never made. Anything else means that
    /// nothing the step wrote may be read: the step is a fault.
    #[allow(clippy::too_many_arguments)]
    async fn stage_out(
        &self,
        dir: &Path,
        run: &Run,
        seq: u32,
        paths: &[String],
        place: Vec<(String, String)>,
        max_file_bytes: u64,
        warm_evidence: &mut Option<WarmPlacementTiming>,
        measurement: &mut StageMeasurement,
    ) -> anyhow::Result<Result<CopiedBack, NotCopied>> {
        let name = format!("qed-{}-{seq:04}-out", short(&run.id));
        let chunks = self
            .settings
            .max_output_bytes
            .div_ceil(self.settings.chunk_bytes)
            + 1;
        // Placement can wait for another Job's node. Only sign after that wait.
        let start = Instant::now();
        let placement = run.placement.enter().await;
        measurement.placement_wait(start);
        let mut chunk_urls = Vec::new();
        for i in 0..chunks {
            chunk_urls.push(
                self.staging
                    .url(
                        Method::PUT,
                        &format!("{}/{name}/{i:06}", run.id),
                        self.settings.collect_url_ttl(),
                    )
                    .await?,
            );
        }
        let index_key = format!("{}/{name}/index", run.id);
        let plan = Plan::Out {
            place,
            paths: paths.to_vec(),
            limits: self.limits(max_file_bytes),
            chunk_bytes: self.settings.chunk_bytes,
            codec: run.codec,
            chunk_urls,
            index_url: self
                .staging
                .url(Method::PUT, &index_key, self.settings.collect_url_ttl())
                .await?,
        };
        // Until the copy back succeeds, the worker does not know what the volume holds there.
        {
            let mut vol = run.volume.lock().await;
            vol.on_volume.retain(|k, _| {
                !paths
                    .iter()
                    .any(|p| k == p || k.starts_with(&format!("{p}/")))
            });
            if let Some(known) = &mut vol.known {
                known.retain(|k| !paths.iter().any(|p| places::overlaps(k, p)));
            }
        }
        if let Err(e) = self
            .collect(run, &name, &plan, placement, warm_evidence, measurement)
            .await?
        {
            return Ok(Err(e));
        }
        let index: Index =
            serde_json::from_slice(&self.staging.get_bytes(&index_key, 4096).await?)?;
        let codec = run.codec;
        let (items, wire_size) = self
            .unpack(dir, run, &name, &index, codec, paths, max_file_bytes)
            .await?;
        let special = items
            .iter()
            .filter(|(_, item)| **item == Item::Other)
            .map(|(rel, _)| rel.clone())
            .collect();
        {
            let mut vol = run.volume.lock().await;
            vol.on_volume.extend(items);
            if let Some(known) = &mut vol.known {
                known.extend(paths.iter().cloned());
            }
        }
        Ok(Ok(CopiedBack {
            size: StageArchiveSize {
                codec,
                raw_bytes: index.size,
                wire_bytes: wire_size,
            },
            special,
            index,
            name,
        }))
    }

    /// Fetch the archive `name` of `run` that `index` describes, check it against the index, and
    /// unpack it into the run's directory in place of what was under `paths`. Returns what it
    /// brought and its length as sent.
    #[allow(clippy::too_many_arguments)]
    async fn unpack(
        &self,
        dir: &Path,
        run: &Run,
        name: &str,
        index: &Index,
        codec: Codec,
        paths: &[String],
        max_file_bytes: u64,
    ) -> anyhow::Result<(BTreeMap<String, Item>, u64)> {
        let max = self.settings.max_output_bytes;
        let digest = index.checked(codec, max, self.settings.chunk_bytes)?;
        let wire_size = digest.wire_digest(codec, max)?.size;
        // checked() also requires the exact chunk count for the bounded wire length.
        std::fs::create_dir_all(self.staging_dir())?;
        let mut local = tempfile::NamedTempFile::new_in(self.staging_dir())?;
        self.fetch_chunks(run, name, wire_size, local.as_file_mut())
            .await?;
        let r = wire::verified(local.as_file_mut(), codec, &digest, max)?;
        Ok((
            self.apply_archive(dir, r, paths, max_file_bytes)?,
            wire_size,
        ))
    }

    /// Put a checked archive in the run's directory in place of what was under `paths`.
    fn apply_archive(
        &self,
        dir: &Path,
        mut r: Box<dyn std::io::BufRead + Send + '_>,
        paths: &[String],
        max_file_bytes: u64,
    ) -> anyhow::Result<BTreeMap<String, Item>> {
        for p in paths {
            let target = dir.join(p);
            if std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_dir()) {
                std::fs::remove_dir_all(&target)?;
            } else if std::fs::symlink_metadata(&target).is_ok() {
                std::fs::remove_file(&target)?;
            }
        }
        let limits = Limits::from(self.limits(max_file_bytes));
        Ok(transfer::read_archive(&mut r, dir, Some(paths), &limits)?)
    }

    async fn fetch_chunks(
        &self,
        run: &Run,
        name: &str,
        wire_size: u64,
        out: &mut std::fs::File,
    ) -> anyhow::Result<()> {
        let part = tempfile::NamedTempFile::new_in(self.staging_dir())?;
        let mut remaining = wire_size;
        for i in 0..wire_size.div_ceil(self.settings.chunk_bytes) {
            let expected = remaining.min(self.settings.chunk_bytes);
            let n = self
                .staging
                .get_to_file(&format!("{}/{name}/{i:06}", run.id), part.path(), expected)
                .await?;
            anyhow::ensure!(
                n == expected,
                "chunk {i} of the outputs is not its named length"
            );
            let copied = std::io::copy(&mut std::fs::File::open(part.path())?, out)?;
            anyhow::ensure!(
                copied == expected,
                "chunk {i} of the outputs changed length"
            );
            remaining -= expected;
        }
        anyhow::ensure!(
            out.metadata()?.len() == wire_size && remaining == 0,
            "the outputs are not as long as their index says"
        );
        Ok(())
    }

    /// Delete the Jobs and volumes of runs that are not running, however new. `running` is read
    /// after the listing: a run is recorded before its volume and Jobs are made, so a listed object
    /// whose run is not running then belongs to a run that ended.
    pub async fn reap<F, R>(&self, running: F) -> anyhow::Result<usize>
    where
        F: FnOnce() -> R,
        R: std::future::Future<Output = anyhow::Result<HashSet<String>>>,
    {
        let listed = self.cluster.labelled().await?;
        let running = running().await?;
        let mut n = 0;
        for l in listed {
            if running.contains(&l.run) {
                continue;
            }
            if l.job {
                self.cluster.delete_job(&l.name).await?;
            } else {
                self.cluster.delete_volume(&l.name).await?;
                self.staging.delete_prefix(&format!("{}/", l.run)).await?;
            }
            n += 1;
        }
        // A bare kernel pod has no Job controller or TTL to clean it up after a worker crash.
        n += self.kernel_pods.reap_kernels(&running).await?;
        Ok(n)
    }

    /// What the quotas leave for runs, with `running` read after the listings as in
    /// [`KubeExecutor::reap`]. `None` when no quota limits anything a run needs.
    pub async fn room<F, R>(&self, running: F) -> anyhow::Result<Option<crate::room::Room>>
    where
        F: FnOnce() -> R,
        R: std::future::Future<Output = anyhow::Result<HashSet<String>>>,
    {
        let listed = self.cluster.labelled().await?;
        let pods = self.cluster.run_pods().await?;
        let quotas = self.cluster.quotas().await?;
        let running = running().await?;
        let need = spec::run_need(&self.settings)?;
        Ok(crate::room::room(&quotas, &need, &listed, &pods, &running))
    }

    /// Retain the phases of every attempt, including attempts that return an error.
    async fn run_once(
        &self,
        cmd: &Command,
        log: &Sender<Vec<u8>>,
        memory_limit_bytes: u64,
        timings: &mut KubernetesStepTiming,
        policy: &RunPolicy,
    ) -> anyhow::Result<Outcome> {
        let start = Instant::now();
        let mut timing = KubernetesAttemptTiming {
            memory_limit_bytes,
            replay_memory_canary: cmd
                .replay_memory_canary
                .then_some(ReplayMemoryCanaryTiming {
                    full_limit_bytes: local::REPLAY_MEMORY_FULL_BYTES,
                    failure: None,
                    retry_timeout_remaining_secs: None,
                    disposition: CanaryDisposition::NoOutcome,
                }),
            ..Default::default()
        };
        let result = self.run_measured(cmd, log, &mut timing, policy).await;
        timing.total_elapsed_ms = elapsed_ms(start);
        timings.attempts.push(timing);
        result
    }

    /// One attempt of a step: its inputs onto the volume, its Job, its outputs back.
    async fn run_measured(
        &self,
        cmd: &Command,
        log: &Sender<Vec<u8>>,
        timing: &mut KubernetesAttemptTiming,
        policy: &RunPolicy,
    ) -> anyhow::Result<Outcome> {
        let dir = spec::run_dir(&self.settings.work_root, cmd).ok_or_else(|| {
            anyhow::anyhow!(
                "the step names no path under {}",
                self.settings.work_root.display()
            )
        })?;
        let mounts = spec::mounts(&dir, cmd)?;
        let codec = stage_codec::choose(
            self.settings.stage_codec,
            self.settings.stage_codec_canary,
            cmd.stage_codec_canary,
        )?;
        let start = Instant::now();
        let volume = self
            .volume_of(&dir, codec, cmd.warm_placement_canary, policy)
            .await;
        timing.volume_elapsed_ms = Some(elapsed_ms(start));
        let run = volume?;
        let rels: Vec<String> = mounts
            .iter()
            .map(|m| m.sub.clone())
            .filter(|s| !s.is_empty())
            .collect();
        anyhow::ensure!(
            rels.len() == mounts.len(),
            "a step may not mount the whole run directory; name the paths it reads and writes"
        );
        let mut writes: Vec<String> = mounts
            .iter()
            .filter(|m| m.writable)
            .map(|m| m.sub.clone())
            .collect();
        let stdout_to = match &cmd.stdout_to {
            Some(out) => Some(transfer::rel_under(&dir, out).ok_or_else(|| {
                anyhow::anyhow!("standard output goes to {}, outside the run", out.display())
            })?),
            None => None,
        };
        writes.extend(stdout_to.iter().cloned());
        let reads: Vec<String> = mounts
            .iter()
            .filter(|m| !m.writable)
            .map(|m| m.sub.clone())
            .collect();
        // Only the trusted standalone build can opportunistically prepare this separate
        // output tree. The extra write claim covers copying and is not a sandbox mount;
        // the normal step mounts and copy-back paths are unchanged.
        let source_export_prestage = cmd.prestage_source_export_dirs
            && cmd.stage == Stage::Build
            && !cmd.network
            && !cmd.strict_dependency_readback
            && cmd.prestage.is_none()
            && cmd.stdout_to.is_none()
            && reads == [prestage::SOURCE_PROJECT]
            && writes == [prestage::SOURCE_BUILD];
        let mut claim_writes = writes.clone();
        if source_export_prestage {
            claim_writes.push(prestage::SOURCE_EXPORT_ROOT.into());
        }
        // The run's share of memory, then the paths: a step that waits for memory holds no path.
        let memory = self.settings.step_reservation_of(cmd)?;
        // The Job's identity, for the journal and for a worker that takes up the run (ADR 0053).
        let template = self.identity_template(&run, &dir, cmd)?;
        // What a run taken up has of this attempt already, by its inputs as they are now: an entry
        // of the journal, which needs no memory, or a Job that still runs, whose memory it holds.
        // Both are checked again once the step holds its paths.
        let mut early = Early::None;
        if run.resumed()
            && let Some(t) = &template
        {
            let id = adopt::identity(t, &adopt::inputs_sha256(&transfer::scan(&dir, &rels)?)?)?;
            if self.journaled(&run, &id).await.is_some() {
                early = Early::Journal;
            } else if let Some(o) = run.take_orphan(&id) {
                early = Early::Job(o);
            } else {
                // A Job the step would delete before it copies anything need not end first.
                self.drop_conflicting(&run, &reads, &claim_writes, false)
                    .await?;
            }
        }
        let start = Instant::now();
        let mut memory_held = match &mut early {
            Early::Journal => adopt::StepMemory::None,
            Early::Job(o) => match o.held_mib.take() {
                Some(mib) => adopt::StepMemory::Held(&run.steps, mib),
                None => self.memory_for(&run, memory).await,
            },
            Early::None => self.memory_for(&run, memory).await,
        };
        timing.memory_wait_ms = Some(elapsed_ms(start));
        // A run taken up copies each step's own paths whole; no pair batch is prepared for it.
        if let Some(preparation) = cmd.prestage.filter(|_| !run.resumed()) {
            if preparation == Prestage::PairExportReaders {
                anyhow::ensure!(
                    cmd.stage == Stage::Replay
                        && writes.is_empty()
                        && !cmd.network
                        && !cmd.replay_memory_canary
                        && cmd.replay_retry_deadline.is_none()
                        && rels.len() == 2
                        && rels.iter().any(|p| p == "exports")
                        && rels.iter().any(|p| p == "scratch" || p == "comparator"),
                    "pair reader preparation requires an ordinary read-only reader"
                );
            }
            let mut measurement = StageMeasurement::new(match preparation {
                Prestage::PairStart => StagingPhase::Prestage,
                Prestage::PairExportReaders => StagingPhase::ReaderPrestage,
            });
            let prepared = self
                .prestage(
                    &dir,
                    &run,
                    preparation,
                    &mut timing.first_warm_placement,
                    &mut measurement,
                )
                .await;
            let phase = measurement.finish();
            staging_failure(phase.phase, &prepared);
            timing.stage_in_elapsed_ms = Some(phase.elapsed_ms);
            timing.staging.push(phase);
            match prepared? {
                Ok(size) => timing.add_stage_in_archive(size),
                Err(why) => {
                    return Ok(fault(format!(
                        "{} could not be copied to its volume: {why}",
                        match preparation {
                            Prestage::PairStart => "the pair's initial files",
                            Prestage::PairExportReaders => "the pair's reader inputs",
                        }
                    )));
                }
            }
        }
        let start = Instant::now();
        let (claimed, identity) = loop {
            let claimed = run.steps.claim(reads.clone(), claim_writes.clone()).await;
            // While the step holds its paths, no other step changes what it mounts.
            let identity = match &template {
                Some(t) => {
                    let inputs = adopt::inputs_sha256(&transfer::scan(&dir, &rels)?)?;
                    Some((adopt::identity(t, &inputs)?, inputs))
                }
                None => None,
            };
            if run.resumed()
                && let Some((id, _)) = &identity
            {
                if let Some(entry) = self.journaled(&run, id).await {
                    if let Early::Job(o) = std::mem::replace(&mut early, Early::None) {
                        self.drop_orphan(&run, o).await?;
                    }
                    if let Some(o) = run.take_orphan(id) {
                        self.drop_orphan(&run, o).await?;
                    }
                    timing.path_wait_ms = Some(elapsed_ms(start));
                    if let Some(outcome) = self
                        .restore(&dir, &run, cmd, entry, &writes, log, timing)
                        .await?
                    {
                        return Ok(outcome);
                    }
                }
                if matches!(memory_held, adopt::StepMemory::None) {
                    // The entry seen before was not the one for the inputs as the step has them.
                    drop(claimed);
                    early = Early::None;
                    memory_held = self.memory_for(&run, memory).await;
                    continue;
                }
            }
            break (claimed, identity);
        };
        timing.path_wait_ms = Some(elapsed_ms(start));
        // A Job of the run that a stopped worker left, with this attempt's identity.
        let mut adopted = None;
        if run.resumed()
            && let Some((id, _)) = &identity
        {
            let early = std::mem::replace(&mut early, Early::None);
            adopted = match early {
                Early::Job(o) if o.identity == *id => Some(o),
                other => {
                    if let Early::Job(o) = other {
                        self.drop_orphan(&run, o).await?;
                    }
                    run.take_orphan(id).map(|mut o| {
                        // The step holds memory of its own.
                        if let Some(mib) = o.held_mib.take() {
                            run.steps.give_back(mib);
                        }
                        o
                    })
                }
            };
        }
        let seq = {
            let mut vol = run.volume.lock().await;
            vol.seq += 1;
            vol.seq
        };
        let mut step_seq = seq;
        let mut step_name = format!("qed-{}-{seq:04}-step", short(&run.id));
        let mut followed = None;
        if let Some(mut o) = adopted {
            // Its inputs are on the volume as they are in the run's directory now: the identity
            // says so.
            let now = transfer::scan(&dir, &rels)?;
            {
                let mut vol = run.volume.lock().await;
                vol.on_volume
                    .retain(|k, _| !rels.iter().any(|p| within(k, p)));
                vol.on_volume.extend(now);
                if let Some(known) = &mut vol.known {
                    known.extend(rels.iter().cloned());
                }
            }
            claimed.staged();
            let (tx, rx) = channel(LOG_QUEUE_CHUNKS);
            let wait = cmd.timeout + Duration::from_secs(900);
            let follow = async {
                let tx = tx;
                self.follow_on_volume(&run, &o.name, &o.uid, wait, &tx, timing)
                    .await
            };
            // Its log goes to the step only once it is known to stand for the attempt. The API
            // serves a log from its latest retained file, so a Job followed late may have lost
            // the start of its log. A step that exited 0 is judged without reading its log; any
            // other end runs again, so that its verdict rests on a log read from the start.
            let (result, kept) = adopt::teed(None, rx, adopt::LOG_CAP, follow).await;
            run.release(&mut o);
            match (result, kept) {
                (Ok((outcome, ended)), Some(kept))
                    if outcome.sandbox_error.is_none() && outcome.exit_code == Some(0) =>
                {
                    for chunk in kept.chunks(16 << 10) {
                        let _ = log.send(chunk.to_vec()).await;
                    }
                    crate::metrics::step_adopted("job");
                    timing.adopted = Some(AdoptedAttempt {
                        from: AdoptedFrom::Job,
                        job: o.name.clone(),
                        identity_sha256: o.identity.clone(),
                    });
                    step_seq = o.seq;
                    step_name = o.name.clone();
                    followed = Some((outcome, Some(kept), ended));
                }
                (result, _) => {
                    if let Err(error) = &result {
                        tracing::warn!(run = %run.id, job = %o.name, error = %format!("{error:#}"),
                            "an adopted step Job could not be followed; the attempt runs again");
                    }
                    self.drop_orphan(&run, o).await?;
                    // What the Job left on the step's paths is not what the run's directory holds:
                    // the attempt copies them whole.
                    {
                        let mut vol = run.volume.lock().await;
                        vol.on_volume
                            .retain(|k, _| !rels.iter().any(|p| within(k, p)));
                        if let Some(known) = &mut vol.known {
                            known.retain(|k| !rels.iter().any(|p| places::overlaps(k, p)));
                        }
                    }
                    *timing = KubernetesAttemptTiming {
                        memory_limit_bytes: timing.memory_limit_bytes,
                        replay_memory_canary: timing.replay_memory_canary,
                        memory_wait_ms: timing.memory_wait_ms,
                        path_wait_ms: timing.path_wait_ms,
                        volume_elapsed_ms: timing.volume_elapsed_ms,
                        ..Default::default()
                    };
                }
            }
        }
        let (outcome, kept, ended) = match followed {
            Some(followed) => followed,
            None => {
                // Nothing a stopped worker left may write what this step copies or runs on, or read
                // what it writes. One that only reads what it reads stays: the copy waits for it.
                self.drop_conflicting(&run, &reads, &claim_writes, true)
                    .await?;
                let mut measurement = StageMeasurement::new(StagingPhase::In);
                let staged = self
                    .stage_in(
                        &dir,
                        &run,
                        &claimed,
                        seq,
                        &rels,
                        &[],
                        false,
                        source_export_prestage,
                        None,
                        &mut timing.first_warm_placement,
                        &mut measurement,
                    )
                    .await;
                let phase = measurement.finish();
                staging_failure(phase.phase, &staged);
                timing.stage_in_elapsed_ms = Some(
                    timing
                        .stage_in_elapsed_ms
                        .unwrap_or(0)
                        .saturating_add(phase.elapsed_ms),
                );
                timing.staging.push(phase);
                match staged? {
                    Ok(size) => timing.add_stage_in_archive(size),
                    Err(why) => {
                        return Ok(fault(format!(
                            "the step's inputs could not be copied to its volume: {why}"
                        )));
                    }
                }
                claimed.staged();
                let mut job = spec::step_job(
                    &self.settings,
                    &step_name,
                    &run.id,
                    &run.claim,
                    &dir,
                    seq,
                    cmd,
                )?;
                if let Some((id, inputs)) = &identity {
                    adopt::annotate(&mut job, id, inputs, memory);
                    if let Some(spec) = job.spec.as_mut() {
                        spec.ttl_seconds_after_finished =
                            Some(i32::try_from(self.step_ttl.as_secs()).unwrap_or(i32::MAX));
                    }
                }
                let (tx, rx) = channel(LOG_QUEUE_CHUNKS);
                let cap = if identity.is_some() {
                    adopt::LOG_CAP
                } else {
                    0
                };
                let wait = cmd.timeout + Duration::from_secs(900);
                let running = async {
                    let tx = tx;
                    self.run_ended_on_volume(
                        &run,
                        job,
                        wait,
                        &tx,
                        timing,
                        cmd.replay_retry_deadline,
                    )
                    .await
                };
                let (outcome, kept) = adopt::teed(Some(log), rx, cap, running).await;
                let (outcome, ended) = match outcome {
                    Ok(outcome) => outcome,
                    Err(e) => {
                        if identity.is_some()
                            && let Err(error) = self.forget_job(&run, &step_name).await
                        {
                            tracing::warn!(run = %run.id, job = %step_name,
                                error = %format!("{error:#}"), "a step Job is left to the reaper");
                        }
                        return Err(e);
                    }
                };
                if timing.job_elapsed_ms.is_none() {
                    // The full retry had insufficient time before submission; no process ran.
                    return Ok(outcome);
                }
                (outcome, kept, ended)
            }
        };
        timing.api_wait_elapsed_ms = Some(outcome.wall_ms);
        timing.container_wall_ms = outcome.container_wall_ms;
        timing.pod_timing = outcome.kubernetes_pod_timing.clone();
        timing.job_exit_code = outcome.exit_code;
        timing.job_signal = outcome.signal;
        timing.job_timed_out = Some(outcome.timed_out);
        timing.job_out_of_memory = Some(outcome.out_of_memory.is_some());
        let place: Vec<(String, String)> = stdout_to
            .into_iter()
            .map(|to| (format!("{}/stdout", spec::step_dir(step_seq)), to))
            .collect();
        let attempt = Attempt {
            identity: identity.map(|(id, _)| id),
            job: step_name,
            seq: step_seq,
            log: kept,
            ended,
        };
        if writes.is_empty() || outcome.timed_out || outcome.sandbox_error.is_some() {
            self.settle(&run, attempt, &outcome, timing, Settled::NotCopied)
                .await?;
            return Ok(outcome);
        }
        let mut measurement = StageMeasurement::new(StagingPhase::Out);
        let staged = self
            .stage_out(
                &dir,
                &run,
                seq,
                &writes,
                place,
                cmd.max_file_bytes,
                &mut timing.first_warm_placement,
                &mut measurement,
            )
            .await;
        let phase = measurement.finish();
        // Only a lost output that faults the step counts. A step that failed is judged by its exit
        // code, and its outputs are not read.
        if outcome.exit_code == Some(0) {
            staging_failure(phase.phase, &staged);
        }
        timing.stage_out_elapsed_ms = Some(phase.elapsed_ms);
        timing.staging.push(phase);
        let (outcome, settled) = match staged {
            Ok(Ok(copied)) => {
                timing.stage_out_archive = Some(copied.size);
                let outcome = Outcome {
                    special_files: copied.special.iter().map(|rel| dir.join(rel)).collect(),
                    ..outcome
                };
                (outcome, Settled::Copied(copied, writes))
            }
            // A step that failed is judged by its exit code; its outputs are not read.
            Ok(Err(_)) | Err(_) if outcome.exit_code != Some(0) => (outcome, Settled::Lost),
            Err(e) if crate::room::no_room(&e).is_some() => {
                if let Err(error) = self
                    .settle(&run, attempt, &outcome, timing, Settled::Lost)
                    .await
                {
                    tracing::warn!(run = %run.id, error = %format!("{error:#}"),
                        "a step Job is left to the reaper");
                }
                return Err(e);
            }
            // After exit 0 a lost output is a fault, never a missing file: the pipeline reads no
            // output of a step with a sandbox error (`Outcome::ok`). The step ran, and its reason
            // says so.
            Ok(Err(why)) => (
                Outcome {
                    sandbox_error: Some(why.to_string()),
                    copy_back_failed: true,
                    ..outcome
                },
                Settled::Lost,
            ),
            Err(e) => (
                Outcome {
                    sandbox_error: Some(e.to_string()),
                    copy_back_failed: true,
                    ..outcome
                },
                Settled::Lost,
            ),
        };
        self.settle(&run, attempt, &outcome, timing, settled)
            .await?;
        Ok(outcome)
    }

    /// Use a journaled attempt (ADR 0053, decision 5): check its log and archive against the
    /// entry's digests, put its outputs in the run's directory, and send its log. `None` when they
    /// do not check out before anything changed: the attempt then runs again.
    #[allow(clippy::too_many_arguments)]
    async fn restore(
        &self,
        dir: &Path,
        run: &Run,
        cmd: &Command,
        entry: adopt::Entry,
        writes: &[String],
        log: &Sender<Vec<u8>>,
        timing: &mut KubernetesAttemptTiming,
    ) -> anyhow::Result<Option<Outcome>> {
        let unusable = |why: String| {
            tracing::warn!(run = %run.id, job = %entry.job, why,
                "a journaled attempt cannot be used; it runs again");
            Ok(None)
        };
        let bytes = match self
            .staging
            .get_bytes(&entry.log.key, entry.log.bytes)
            .await
        {
            Ok(bytes) => bytes,
            Err(e) => return unusable(format!("its log cannot be read: {e:#}")),
        };
        if bytes.len() as u64 != entry.log.bytes
            || hex::encode(Sha256::digest(&bytes)) != entry.log.sha256
        {
            return unusable("its log is not the one journaled".into());
        }
        let checked = match &entry.out {
            None => None,
            Some(out) if out.paths != writes => {
                return unusable("it copied back other paths".into());
            }
            Some(out) => {
                let codec = out.index.codec;
                let max = self.settings.max_output_bytes;
                let fetched = async {
                    let digest = out.index.checked(codec, max, self.settings.chunk_bytes)?;
                    let wire_size = digest.wire_digest(codec, max)?.size;
                    std::fs::create_dir_all(self.staging_dir())?;
                    let mut local = tempfile::NamedTempFile::new_in(self.staging_dir())?;
                    self.fetch_chunks(run, &out.name, wire_size, local.as_file_mut())
                        .await?;
                    anyhow::Ok((local, digest))
                }
                .await;
                match fetched {
                    Ok(fetched) => Some((fetched, codec, max)),
                    Err(e) => return unusable(format!("its outputs cannot be read: {e:#}")),
                }
            }
        };
        // What the volume holds under the step's paths is not what the run's directory will.
        {
            let mut vol = run.volume.lock().await;
            vol.on_volume
                .retain(|k, _| !writes.iter().any(|p| within(k, p)));
            if let Some(known) = &mut vol.known {
                known.retain(|k| !writes.iter().any(|p| places::overlaps(k, p)));
            }
        }
        let mut special = Vec::new();
        if let Some(((mut local, digest), codec, max)) = checked {
            let r = match wire::verified(local.as_file_mut(), codec, &digest, max) {
                Ok(r) => r,
                Err(e) => {
                    return unusable(format!("its outputs are not the ones journaled: {e:#}"));
                }
            };
            // From here the run's directory changes: an error ends the attempt.
            let items = self.apply_archive(dir, r, writes, cmd.max_file_bytes)?;
            special = items
                .iter()
                .filter(|(_, item)| **item == Item::Other)
                .map(|(rel, _)| rel.clone())
                .collect();
        }
        for chunk in bytes.chunks(16 << 10) {
            let _ = log.send(chunk.to_vec()).await;
        }
        crate::metrics::step_adopted("journal");
        *timing = KubernetesAttemptTiming {
            adopted: Some(AdoptedAttempt {
                from: AdoptedFrom::Journal,
                job: entry.job.clone(),
                identity_sha256: entry.identity_sha256.clone(),
            }),
            ..entry.timing
        };
        Ok(Some(entry.outcome.outcome(dir, &special)))
    }

    /// Follow a step Job of the run that a stopped worker left, as [`KubeExecutor::run_on_volume`]
    /// runs one: it counts as a live pod of the run already.
    async fn follow_on_volume(
        &self,
        run: &Run,
        name: &str,
        uid: &str,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        timing: &mut KubernetesAttemptTiming,
    ) -> anyhow::Result<(Outcome, Option<k8s_openapi::api::core::v1::PodStatus>)> {
        run.fenced()?;
        let start = Instant::now();
        let ran = self
            .cluster
            .follow_job(name, uid, wait, log, run.fast_terminal_poll)
            .await;
        timing.job_elapsed_ms = Some(elapsed_ms(start));
        let ran = ran?;
        if let Some(node) = ran.node {
            run.volume.lock().await.node = Some(node);
        }
        Ok((ran.outcome, ran.ended))
    }

    /// Journal an attempt whose Job is kept (one with an identity) when it ended and what it wrote
    /// was copied back and checked, then delete its Job. The run goes on only once the Job is
    /// gone: a step Job a worker that takes up the run finds is one whose step still held its
    /// paths, so that no later step changed what it read or wrote (ADR 0053, decision 8).
    async fn settle(
        &self,
        run: &Run,
        attempt: Attempt,
        outcome: &Outcome,
        timing: &KubernetesAttemptTiming,
        settled: Settled,
    ) -> anyhow::Result<()> {
        let Some(identity) = attempt.identity else {
            return Ok(());
        };
        let out = match settled {
            Settled::Lost => None,
            Settled::NotCopied => Some(None),
            Settled::Copied(copied, paths) => Some(Some(adopt::CopiedOut {
                name: copied.name,
                paths,
                index: copied.index,
                special_files: copied.special,
            })),
        };
        if let (Some(out), Some(log), Some(status), None, false) = (
            out,
            attempt.log,
            attempt.ended,
            &outcome.sandbox_error,
            outcome.copy_back_failed,
        ) {
            let entry = adopt::Entry {
                format: adopt::ENTRY_FORMAT.into(),
                identity_sha256: identity,
                job: attempt.job.clone(),
                seq: attempt.seq,
                outcome: adopt::Ended::of(outcome, status),
                timing: timing.clone(),
                log: adopt::Logged {
                    key: String::new(),
                    bytes: 0,
                    sha256: String::new(),
                },
                out,
            };
            self.journal_attempt(run, entry, log).await;
        }
        self.forget_job(run, &attempt.job)
            .await
            .map_err(|e| e.context(format!("the step Job {} could not be deleted", attempt.job)))
    }

    /// Delete a kept step Job, while this worker may.
    async fn forget_job(&self, run: &Run, name: &str) -> anyhow::Result<()> {
        run.fenced()?;
        self.cluster.delete_job(name).await
    }

    async fn run_with_memory_retry(
        &self,
        cmd: Command,
        log: &Sender<Vec<u8>>,
        asked: u64,
        most: u64,
        timings: &mut KubernetesStepTiming,
        policy: &RunPolicy,
    ) -> anyhow::Result<Outcome> {
        let read_only_replay = cmd.stage == Stage::Replay
            && cmd.rw.is_empty()
            && cmd.stdout_to.is_none()
            && cmd.prestage.is_none()
            && !cmd.network;
        if cmd.replay_retry_deadline.is_some() {
            anyhow::ensure!(
                read_only_replay
                    && !cmd.replay_memory_canary
                    && cmd.memory.is_none()
                    && asked == most
                    && most == local::REPLAY_MEMORY_FULL_BYTES,
                "a counted replay retry requires the full 10Gi limit and no reduced tier"
            );
        }
        if cmd.replay_memory_canary {
            anyhow::ensure!(
                asked == local::REPLAY_MEMORY_CANARY_BYTES
                    && most == local::REPLAY_MEMORY_FULL_BYTES
                    && read_only_replay
                    && cmd.replay_retry_deadline.is_none(),
                "the counted replay memory canary requires a read-only replay at 5Gi with a 10Gi full limit"
            );
            return self
                .run_counted_replay_canary(cmd, log, asked, most, timings, policy)
                .await;
        }
        // More than the step memory needs a node with that much free. When no node has it, the
        // refusal says how much the step asked for, so that a library replay root counts it as an
        // interruption, bounded by its interruptions, and not as a wait for room without end (ADR
        // 0048, decision 4). A quota's refusal stays a wait for room.
        let step_memory = spec::memory_bytes(&self.settings.step_memory)?;
        let first = match self.run_once(&cmd, log, asked, timings, policy).await {
            Ok(first) => first,
            Err(e) if asked > step_memory => return Err(asking(e, asked)),
            Err(e) => return Err(e),
        };
        if !first.may_be_out_of_memory() {
            return Ok(first);
        }
        if asked >= most {
            return Ok(Outcome {
                out_of_memory: first.out_of_memory.map(|_| asked),
                ..first
            });
        }
        // A step that asked for less than it may use, its measured need or the step memory where
        // its command names more, and ran out of it runs once more with the most: what it asked
        // for was too little, which says nothing about the step's inputs. An end with
        // `RUNTIME_ERROR_EXIT` may be such a kill, and the step runs once more after it too. Its
        // record says what it was.
        let notice = if first.out_of_memory.is_some() {
            local::memory_retry_notice(asked, most)
        } else {
            local::runtime_error_retry_notice(asked, most)
        };
        let _ = log.send(notice).await;
        let above_step_memory = most > step_memory;
        let again = match self
            .run_once(
                &Command {
                    memory: Some(most),
                    ..cmd
                },
                log,
                most,
                timings,
                policy,
            )
            .await
        {
            Ok(again) => again,
            Err(e) if above_step_memory => return Err(asking(e, most)),
            Err(e) => return Err(e),
        };
        Ok(Outcome {
            out_of_memory: again.out_of_memory.map(|_| most),
            ran_out_of_memory_at: first.out_of_memory.map(|_| asked),
            ran_again_after_runtime_error_at: first.runtime_error_exit.then_some(asked),
            wall_ms: first.wall_ms + again.wall_ms,
            ..again
        })
    }

    async fn run_counted_replay_canary(
        &self,
        cmd: Command,
        log: &Sender<Vec<u8>>,
        asked: u64,
        most: u64,
        timings: &mut KubernetesStepTiming,
        policy: &RunPolicy,
    ) -> anyhow::Result<Outcome> {
        let started = Instant::now();
        // A typed error (including NoRoom) is not a process outcome and must propagate.
        let first = self.run_once(&cmd, log, asked, timings, policy).await?;
        let evidence = timings
            .attempts
            .last_mut()
            .and_then(|a| a.replay_memory_canary.as_mut())
            .ok_or_else(|| anyhow::anyhow!("the reduced replay attempt has no timing record"))?;
        let Some(failure) = replay_memory::failure(&first) else {
            evidence.disposition = CanaryDisposition::Accepted;
            return Ok(first);
        };
        evidence.failure = Some(failure);
        let _ = log.send(format!("\n[qed: the counted replay at {} MiB did not succeed ({failure:?}); it needs a full-limit retry]\n", asked >> 20).into_bytes()).await;
        let remaining = replay_memory::remaining(cmd.timeout, started.elapsed(), first.wall_ms);
        evidence.retry_timeout_remaining_secs = Some(remaining.as_secs());
        if remaining < spec::MIN_POD_DEADLINE {
            evidence.disposition = CanaryDisposition::InsufficientBudget;
            return Ok(Outcome {
                exit_code: None,
                signal: None,
                out_of_memory: None,
                timed_out: false,
                sandbox_error: Some("the counted replay at 5Gi did not succeed and has insufficient enforceable time for its full-limit retry".into()),
                ..first
            });
        }
        evidence.disposition = CanaryDisposition::RetryFull;
        let deadline = Instant::now()
            .checked_add(remaining)
            .ok_or_else(|| anyhow::anyhow!("the retry deadline is out of range"))?;
        let retry = Command {
            memory: None,
            replay_memory_canary: false,
            replay_retry_deadline: Some(deadline),
            timeout: remaining,
            ..cmd
        };
        let retry_timings = &mut *timings;
        let again = local::capture_retry_log(log, |retry_log| async move {
            self.run_once(&retry, &retry_log, most, retry_timings, policy)
                .await
        })
        .await?;
        let submitted = timings
            .attempts
            .last()
            .is_some_and(|t| t.job_elapsed_ms.is_some());
        if timings
            .attempts
            .last()
            .and_then(|t| t.full_retry_timeout_remaining_secs)
            .is_some_and(|remaining| remaining < spec::MIN_POD_DEADLINE.as_secs())
        {
            // The retry attempted setup but could not submit its Job within the budget.
            let first_index = timings.attempts.len().saturating_sub(2);
            if let Some(evidence) = timings
                .attempts
                .get_mut(first_index)
                .and_then(|t| t.replay_memory_canary.as_mut())
            {
                evidence.disposition = CanaryDisposition::InsufficientBudget;
            }
        }
        Ok(Outcome {
            out_of_memory: again.out_of_memory.map(|_| most),
            ran_out_of_memory_at: (first.out_of_memory.is_some() && submitted).then_some(asked),
            wall_ms: first.wall_ms.saturating_add(again.wall_ms),
            cpu_ms: first.cpu_ms.saturating_add(again.cpu_ms),
            peak_memory_bytes: first.peak_memory_bytes.max(again.peak_memory_bytes),
            log_incomplete: first.log_incomplete || again.log_incomplete,
            log_transport_interrupted: first.log_transport_interrupted
                || again.log_transport_interrupted,
            ..again
        })
    }
}

/// What a step's copy back brought: the archive's size, the special files among its paths
/// (relative to the run), its checked index and the `collect` Job's name, under which it is staged.
#[derive(Debug)]
struct CopiedBack {
    size: StageArchiveSize,
    special: Vec<String>,
    index: Index,
    name: String,
}

/// What a resumed run found of an attempt before the step took its memory.
enum Early {
    None,
    Journal,
    Job(adopt::Orphan),
}

/// An attempt's Job, for its journal entry.
struct Attempt {
    /// `None` when the journal does not stand for the attempt: its Job was not kept.
    identity: Option<String>,
    job: String,
    seq: u32,
    /// Its log, when it was at most [`adopt::LOG_CAP`].
    log: Option<Vec<u8>>,
    /// How its pod ended, as the API server said ([`cluster::ended_status`]).
    ended: Option<k8s_openapi::api::core::v1::PodStatus>,
}

/// What became of an attempt's outputs.
enum Settled {
    /// Not copied back: it wrote nothing, timed out, or did not run.
    NotCopied,
    /// Copied back and checked, from these paths.
    Copied(CopiedBack, Vec<String>),
    /// The copy back failed.
    Lost,
}

/// Whether `p` is `k` or under it.
fn within(p: &str, k: &str) -> bool {
    p == k || (p.len() > k.len() && p.starts_with(k) && p[k.len()..].starts_with('/'))
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn short(run: &str) -> String {
    run.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn fault(why: String) -> Outcome {
    Outcome {
        sandbox_error: Some(why),
        ..Default::default()
    }
}

/// What failed in a copy to or from a run's volume. A submitted file decides what its step leaves,
/// so it can cause `Outputs` and `Volume`; only `Storage` says that the staging bucket is unwell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagingCause {
    /// A request to the staging bucket failed: the worker's own, or the `collect` Job's.
    Storage,
    /// What the step left cannot be archived: the `collect` Job or the worker refused it.
    Outputs,
    /// The `collect` Job could not read or write the volume.
    Volume,
    /// The `collect` Job did not start, did not finish, or failed some other way.
    Collector,
    /// Anything else: an archive or index that does not check out, the worker's disk, the API
    /// server.
    Other,
}

impl StagingCause {
    fn label(self) -> &'static str {
        match self {
            StagingCause::Storage => "storage",
            StagingCause::Outputs => "outputs",
            StagingCause::Volume => "volume",
            StagingCause::Collector => "collector",
            StagingCause::Other => "other",
        }
    }

    /// The cause of an error of the worker's own part of a copy.
    fn of_worker_error(phase: StagingPhase, e: &anyhow::Error) -> StagingCause {
        if e.chain().any(|c| c.is::<object_store::Error>()) {
            StagingCause::Storage
        } else if phase == StagingPhase::Out
            && e.chain().any(|c| {
                matches!(
                    c.downcast_ref::<transfer::TransferError>(),
                    Some(transfer::TransferError::Refused(_))
                )
            })
        {
            StagingCause::Outputs
        } else {
            StagingCause::Other
        }
    }
}

/// A copy to or from a run's volume that did not complete: what failed, and why.
#[derive(Debug)]
struct NotCopied {
    cause: StagingCause,
    why: String,
}

impl std::fmt::Display for NotCopied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

/// Count a copy to or from a run's volume that did not complete and so faults its step, by what
/// failed ([`StagingCause`]). A refusal for room is none of these: its run waits without a
/// verdict.
fn staging_failure<T>(phase: StagingPhase, result: &anyhow::Result<Result<T, NotCopied>>) {
    let cause = match result {
        Ok(Ok(_)) => return,
        Ok(Err(not)) => not.cause,
        Err(e) if crate::room::no_room(e).is_some() => return,
        Err(e) => StagingCause::of_worker_error(phase, e),
    };
    crate::metrics::staging_failed(phase, cause.label());
}

impl KubeExecutor {
    async fn run_with_policy(
        &self,
        cmd: Command,
        log: Sender<Vec<u8>>,
        policy: &RunPolicy,
    ) -> anyhow::Result<Outcome> {
        let slot_fault = match self.try_slot(&cmd, &log).await {
            Some(Ok(outcome)) => return Ok(outcome),
            Some(Err(why)) => Some(why),
            None => None,
        };
        let asked = self.settings.step_memory_of(&cmd)?;
        let most = self.settings.most_memory_of(&cmd)?;
        let mut timings = KubernetesStepTiming::default();
        let result = self
            .run_with_memory_retry(cmd, &log, asked, most, &mut timings, policy)
            .await;
        match result {
            Ok(mut outcome) => {
                outcome.kubernetes_timing = Some(timings);
                outcome.slot_fault = slot_fault;
                Ok(outcome)
            }
            Err(error) => Err(KubernetesTimingError::new(error, timings).into()),
        }
    }
}

#[async_trait]
impl Executor for KubeExecutor {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        self.run_with_policy(cmd, log, &RunPolicy::default()).await
    }

    /// A batch of a pair group runs in one pod, each member in a sandbox of its own (ADR 0046,
    /// decision 3).
    async fn run_batch(
        &self,
        batch: Vec<qed_verify::group::BatchCommand>,
    ) -> Vec<anyhow::Result<Outcome>> {
        if self.slots.is_none() {
            return self.run_shared(batch).await;
        }
        // A member with a slot plan tries a slot first; the rest share the batch pod as before.
        let tried =
            futures::future::join_all(batch.iter().map(|c| self.try_slot(&c.cmd, &c.log))).await;
        let mut served = Vec::with_capacity(tried.len());
        let mut faults = Vec::new();
        let mut rest = Vec::new();
        for (c, t) in batch.into_iter().zip(tried) {
            match t {
                Some(Ok(outcome)) => served.push(Some(outcome)),
                t => {
                    served.push(None);
                    faults.push(t.and_then(Result::err));
                    rest.push(c);
                }
            }
        }
        let mut ran = if rest.is_empty() {
            Vec::new()
        } else {
            self.run_shared(rest).await
        }
        .into_iter()
        .zip(faults);
        served
            .into_iter()
            .map(|s| match s {
                Some(outcome) => Ok(outcome),
                None => match ran.next() {
                    Some((result, fault)) => result.map(|mut o| {
                        o.slot_fault = fault;
                        o
                    }),
                    None => Err(anyhow::anyhow!(
                        "the batch pod gave fewer outcomes than members"
                    )),
                },
            })
            .collect()
    }

    fn batches_share_a_sandbox(&self) -> bool {
        true
    }

    /// The batch pod's gVisor sandbox and each member's own inside it. Not `job:`: another member
    /// runs before a member's outputs are copied back, so its modules are never recorded for reuse
    /// across accounts (ADR 0023, `module::BATCH_SANDBOX_PREFIX`).
    fn batch_sandbox(&self) -> String {
        format!(
            "{}{}+{}",
            qed_core::module::BATCH_SANDBOX_PREFIX,
            self.settings.runtime_class,
            local::Sandbox::Nested.short()
        )
    }

    async fn finish(&self, work: &Path) {
        // Only what was made under the registration of the run's fence goes: the calling task's,
        // since a task finishes its run while it holds that registration, and no other task of
        // this worker registers the run meanwhile (ADR 0053, decision 10). The registration itself
        // ends when the task drops it, after it removed the run's directory.
        let (vol, pending) = {
            let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            let fences = self.fences.lock().unwrap_or_else(|e| e.into_inner());
            let registered = adopt::run_of(work).and_then(|id| fences.get(&id).cloned());
            let ours = |made: Option<&Fence>| adopt::made_under(made, registered.as_ref());
            let vol = match runs.get(work) {
                Some(v) if !ours(v.fence.as_ref()) => {
                    tracing::warn!(run = %v.id, "the run is another task's; it is left as it is");
                    return;
                }
                Some(_) => runs.remove(work),
                None => None,
            };
            let pending = match pending.get(work) {
                Some(p) if !ours(p.fence.as_ref()) => None,
                Some(_) => pending.remove(work),
                None => None,
            };
            (vol, pending)
        };
        let Some(vol) = vol else {
            // A run taken up that ended before its first step: the step Jobs it adopted go, and
            // its volume is the reaper's.
            if let Some(p) = pending
                && p.fence.as_ref().is_none_or(|f| f.holds())
            {
                for o in p.orphans {
                    crate::metrics::step_adopted("orphan");
                    if let Err(e) = self.cluster.delete_job(&o.name).await {
                        tracing::warn!(job = %o.name, error = %e, "an adopted Job stays until the reaper removes it");
                    }
                }
            }
            return;
        };
        // A worker whose lease may have run out leaves the run to the one that took it up.
        if let Err(e) = vol.fenced() {
            tracing::warn!(run = %vol.id, error = %e, "the run's Jobs and volume are left to the reaper");
            return;
        }
        // Keep the run observable during local cleanup, without claiming actual object drain.
        let _cleanup = self.assignments.cleanup(&vol.id);
        // Step Jobs a stopped worker left that no step took up.
        if let Some(adoption) = &vol.adoption {
            let left: Vec<adopt::Orphan> = adoption
                .orphans
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain(..)
                .collect();
            for o in left {
                crate::metrics::step_adopted("orphan");
                if let Err(e) = self.cluster.delete_job(&o.name).await {
                    tracing::warn!(job = %o.name, error = %e, "an adopted Job stays until the reaper removes it");
                }
            }
        }
        let _known = vol.volume.lock().await;
        if let Err(e) = self.cluster.delete_volume(&vol.claim).await {
            tracing::warn!(claim = %vol.claim, error = %e, "the run's volume stays until the reaper removes it");
        }
        if let Err(e) = self.staging.delete_prefix(&format!("{}/", vol.id)).await {
            tracing::warn!(run = %vol.id, error = %e, "staged files stay until the bucket expires them");
        }
    }

    fn steps_at_once(&self) -> usize {
        self.settings.run_steps
    }

    fn minimum_step_timeout(&self) -> Duration {
        spec::MIN_POD_DEADLINE
    }

    fn sandbox(&self) -> String {
        format!("job:{}", self.settings.runtime_class)
    }

    fn image(&self) -> String {
        self.settings.image.clone()
    }

    fn host(&self) -> String {
        "kubernetes".into()
    }
}

/// A run-scoped executor for the operator-selected canary, with identical execution and cleanup.
pub(crate) struct RunPolicyExecutor<'a> {
    inner: &'a KubeExecutor,
    policy: RunPolicy,
}

#[async_trait]
impl Executor for RunPolicyExecutor<'_> {
    async fn run(&self, cmd: Command, log: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
        self.inner.run_with_policy(cmd, log, &self.policy).await
    }

    async fn finish(&self, work: &Path) {
        self.inner.finish(work).await
    }

    fn steps_at_once(&self) -> usize {
        self.inner.steps_at_once()
    }

    fn minimum_step_timeout(&self) -> Duration {
        self.inner.minimum_step_timeout()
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

/// `text` with the query string of every http(s) URL in it replaced by `?…`: the collect step's
/// URLs are pre-signed, and their query strings are credentials.
fn without_query_strings(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest
        .find("http://")
        .into_iter()
        .chain(rest.find("https://"))
        .min()
    {
        out.push_str(&rest[..start]);
        let url = &rest[start..];
        let end = url
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | ']'))
            .unwrap_or(url.len());
        match url[..end].find('?') {
            Some(q) => {
                out.push_str(&url[..=q]);
                out.push('…');
            }
            None => out.push_str(&url[..end]),
        }
        rest = &url[end..];
    }
    out.push_str(rest);
    out
}

/// `e` with the memory a refused step asked for, when no node had room for it
/// (`NoRoom::retry_memory`). A quota's refusal stays a wait for room: a run that ends frees it.
fn asking(e: anyhow::Error, memory: u64) -> anyhow::Error {
    match crate::room::no_room(&e) {
        Some(refusal) if refusal.no_node => crate::room::NoRoom {
            retry_memory: Some(memory),
            ..refusal.clone()
        }
        .into(),
        _ => e,
    }
}

#[cfg(test)]
mod tests;
