//! Slots: ready sandboxes that serve one step each (ADR 0055, decisions 2 to 4 and 8;
//! docs/verification.md, "Slots").
//!
//! A slot is a bare pod in `qed-verify` that runs `qed-verify slot --role <role>`: it loads the
//! role's trusted state, then waits on its standard input. The worker keeps a few ready per pool.
//! A pool is keyed by the identity of what its slots loaded ([`PoolSpec`]): the verifier image,
//! the environment and its image, the role and kernel, the exact import closure, the runtime class
//! and the resources. A step whose command carries a slot plan
//! ([`qed_verify::slot::Plan`]) takes a ready slot of its pool when there is one:
//!
//! 1. the slot is leased to the step under the claim that holds the job, in a transaction that
//!    locks it (`slot_leases::lease`); the lease's generation is unique;
//! 2. the worker attaches through the API server (`pods/attach`), writes the framed request with a
//!    key for this lease alone, and closes standard input;
//! 3. it reads the slot's answer, every frame sealed under that key and bound to the lease and its
//!    generation, hashing and bounding every output, and the log on standard error;
//! 4. it takes the exit code from the API server by a watch, and requires the result frame to agree;
//! 5. the lease is ended while the claim holds, and the pod deleted. The run is recorded only with
//!    every lease it names ended and recorded in the transaction that holds the job.
//!
//! No slot serves twice: a slot leaves the ready queue when it is leased, its pod is deleted after,
//! and `slot_leases` refuses a second lease of a pod's name. On any fault the lease is void, the pod
//! deleted, and the step runs as it would without slots ([`Unserved`]).
//!
//! With `QED_SLOT_ENVIRONMENTS` empty or `QED_SLOT_SHARE` at 0, the default, the worker makes no
//! slot and every step runs as before.

pub mod cluster;
pub mod metrics;
#[cfg(test)]
mod runsc;
#[cfg(test)]
pub(crate) mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use k8s_openapi::api::core::v1::Pod;
use qed_core::db::slot_leases::{self, Claim, Lease, Named};
use qed_verify::slot::frame::{self, AnswerReader, Header, InputMeta, LeaseKey};
use qed_verify::slot::{Placement, Plan, PlanSource, RoleKind};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;

pub use cluster::{Attached, Exit, KubeSlotCluster, SlotCluster, SlotPod};
pub use metrics::describe as describe_metrics;

use crate::kube::{Fence, Quota};

/// The label of the worker process that made a slot.
pub const OWNER_LABEL: &str = "qed.so/slot-owner";
/// The label of a slot's pool.
pub const POOL_LABEL: &str = "qed.so/slot-pool";
/// Every slot pod's name starts so; the admission policy requires it of a pod labelled
/// `qed.so/step: slot` and of no other.
pub const NAME_PREFIX: &str = "qed-slot-";

/// The longest `activeDeadlineSeconds` the admission policy admits for a slot pod.
pub const MAX_DEADLINE_SECS: u64 = 3600;

/// The longest a worker may wait for a slot to start. A different worker can have a longer
/// pending timeout than ours during a rollout.
const MAX_PENDING_SECS: u64 = 600;

/// What a slot pod's deadline allows beyond its age limit and one command.
const DEADLINE_MARGIN_SECS: u64 = 120;

/// How long an attach to a slot may take to open. One that does not is a fault, and the slot is
/// deleted.
const ATTACH_WITHIN: Duration = Duration::from_secs(20);

/// The input bytes the worker holds for slot steps at once, across all of them. A step holds its
/// in-memory inputs and one frame of its file inputs at a time ([`frame::MAX_FRAME`]); a step
/// that cannot have its share within [`INPUT_WAIT`] runs as a Job. Answers are bounded apart: at
/// most `QED_SLOT_MAX` slots serve at once, each within its role's caps.
pub const INPUT_BUFFER_BYTES: u64 = 64 << 20;

/// How long a step waits for its share of [`INPUT_BUFFER_BYTES`].
const INPUT_WAIT: Duration = Duration::from_secs(10);

/// The `app.kubernetes.io/name` of every slot pod.
const SLOT_NAME: &str = "qed-verify-slot";

/// The longest the refill waits after slots that did not become ready.
const MAX_BACKOFF: Duration = Duration::from_secs(300);

/// The refill looks at the pools at least this often.
const REFILL_EVERY: Duration = Duration::from_secs(5);

/// How slots run, from the worker's environment (docs/operations.md, "Slots").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// `QED_SLOT_ENVIRONMENTS`: the environments whose steps slots may serve, comma-separated.
    /// Empty by default: no slot.
    pub environments: BTreeSet<String>,
    /// `QED_SLOT_SHARE`: the percentage of runs, by their id, whose steps slots may serve. 0 by
    /// default.
    pub share: u8,
    /// `QED_SLOT_READY`: the ready slots a pool keeps while it is in use. 1 by default.
    pub ready: usize,
    /// `QED_SLOT_MAX`: the most slot pods the worker keeps, ready and busy. 12 by default.
    pub max: usize,
    /// `QED_SLOT_MEMORY`: a slot's memory request and limit. 1Gi by default.
    pub memory: String,
    /// `QED_SLOT_LIBRARY_MEMORY`: the memory limit of a slot that imports more of the library than
    /// `Init` before its request comes. It still requests `QED_SLOT_MEMORY`: such a slot holds
    /// about 0.65 GiB once ready, and needs the rest while a node reads the library for the first
    /// time (the page cache is charged to it) and for a proof that takes much memory.
    /// `QED_SLOT_MEMORY` by default, and never less.
    pub library_memory: String,
    /// `QED_SLOT_CPU`: a slot's CPU request; its limit is 2. 500m by default.
    pub cpu: String,
    /// `QED_SLOT_STEP_SECS`: wall seconds a slot's command may take. 60 by default.
    pub wall_secs: u64,
    /// `QED_SLOT_CPU_SECS`: CPU seconds a slot's command may use (ADR 0056: 30 s per counted
    /// kernel). 30 by default.
    pub cpu_secs: u64,
    /// `QED_SLOT_MAX_AGE_SECS`: a ready slot older than this is replaced. 600 by default.
    pub max_age_secs: u64,
    /// `QED_SLOT_IDLE_SECS`: a pool no step asked for in this long keeps no ready slot. 900 by
    /// default.
    pub idle_secs: u64,
    /// `QED_SLOT_PENDING_SECS`: a slot pod not running this long after its creation is deleted,
    /// and the refill makes another. `activeDeadlineSeconds` counts from the pod's start only, so
    /// it never ends a pod that is not scheduled. 120 by default, 10 to 600.
    pub pending_secs: u64,
    /// `QED_SLOT_INPUT_MIB`: the most a step's inputs may weigh in a slot, at most the role's cap.
    /// Heavier steps run as Jobs, which stream their inputs from the run's volume. 64 MiB by
    /// default, 1 to 256.
    pub input_bytes: u64,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            environments: BTreeSet::new(),
            share: 0,
            ready: 1,
            max: 12,
            memory: "1Gi".into(),
            library_memory: "1Gi".into(),
            cpu: "500m".into(),
            wall_secs: 60,
            cpu_secs: 30,
            max_age_secs: 600,
            idle_secs: 900,
            pending_secs: 120,
            input_bytes: 64 << 20,
        }
    }
}

impl Settings {
    pub fn from_vars(var: &impl Fn(&str) -> Option<String>) -> anyhow::Result<Settings> {
        // An empty setting is an unset one.
        let var = |name: &str| var(name).filter(|v| !v.trim().is_empty());
        let d = Settings::default();
        let number = |name: &str, default: u64, most: u64| -> anyhow::Result<u64> {
            match var(name) {
                None => Ok(default),
                Some(v) => v
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n <= most)
                    .ok_or_else(|| {
                        anyhow::anyhow!("{name} is {v:?}: give a whole number from 0 to {most}")
                    }),
            }
        };
        let environments: BTreeSet<String> = var("QED_SLOT_ENVIRONMENTS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let memory = var("QED_SLOT_MEMORY").unwrap_or(d.memory);
        let settings = Settings {
            environments,
            share: number("QED_SLOT_SHARE", 0, 100)? as u8,
            ready: number("QED_SLOT_READY", d.ready as u64, 16)? as usize,
            max: number("QED_SLOT_MAX", d.max as u64, 64)? as usize,
            library_memory: var("QED_SLOT_LIBRARY_MEMORY").unwrap_or_else(|| memory.clone()),
            memory,
            cpu: var("QED_SLOT_CPU").unwrap_or(d.cpu),
            wall_secs: number("QED_SLOT_STEP_SECS", d.wall_secs, 3600)?.max(1),
            cpu_secs: number("QED_SLOT_CPU_SECS", d.cpu_secs, 3600)?.max(1),
            max_age_secs: number("QED_SLOT_MAX_AGE_SECS", d.max_age_secs, 86_400)?.max(60),
            idle_secs: number("QED_SLOT_IDLE_SECS", d.idle_secs, 86_400)?,
            pending_secs: number("QED_SLOT_PENDING_SECS", d.pending_secs, MAX_PENDING_SECS)?
                .max(10),
            input_bytes: number("QED_SLOT_INPUT_MIB", d.input_bytes >> 20, 256)?.max(1) << 20,
        };
        anyhow::ensure!(
            settings.deadline_secs() <= MAX_DEADLINE_SECS,
            "QED_SLOT_MAX_AGE_SECS ({}) and QED_SLOT_STEP_SECS ({}) leave a slot pod {} s, and the \
             admission policy allows at most {MAX_DEADLINE_SECS}: lower them to {} s together",
            settings.max_age_secs,
            settings.wall_secs,
            settings.deadline_secs(),
            MAX_DEADLINE_SECS - DEADLINE_MARGIN_SECS,
        );
        let least = crate::kube::spec::memory_bytes(&settings.memory)
            .map_err(|e| anyhow::anyhow!("QED_SLOT_MEMORY is {:?}: {e}", settings.memory))?;
        let library = crate::kube::spec::memory_bytes(&settings.library_memory).map_err(|e| {
            anyhow::anyhow!(
                "QED_SLOT_LIBRARY_MEMORY is {:?}: {e}",
                settings.library_memory
            )
        })?;
        anyhow::ensure!(
            library >= least,
            "QED_SLOT_LIBRARY_MEMORY ({}) is less than QED_SLOT_MEMORY ({})",
            settings.library_memory,
            settings.memory
        );
        anyhow::ensure!(
            crate::kube::cluster::amount("cpu", &settings.cpu).is_some(),
            "QED_SLOT_CPU is {:?}, which is not an amount of CPU",
            settings.cpu
        );
        Ok(settings)
    }

    /// A slot pod's `activeDeadlineSeconds`: its age limit, one command's and a margin. Past it
    /// the kubelet ends the pod, so a slot a gone worker left ends by itself.
    pub fn deadline_secs(&self) -> u64 {
        self.max_age_secs + self.wall_secs + DEADLINE_MARGIN_SECS
    }

    /// Whether slots may serve anything.
    pub fn on(&self) -> bool {
        !self.environments.is_empty() && self.share > 0
    }

    /// Whether slots may serve the steps of run `run` in `environment`: its environment is listed,
    /// and its id falls in the share. A run's choice never changes.
    pub fn chosen(&self, environment: &str, run: &str) -> bool {
        if !self.on() || !self.environments.contains(environment) {
            return false;
        }
        let h = Sha256::digest(run.as_bytes());
        (u16::from_be_bytes([h[0], h[1]]) % 100) < u16::from(self.share)
    }

    /// Whether a step that asks for `memory` bytes fits in a slot's memory. A step that names
    /// none (a counted kernel, at the executor's default) is tried; one that runs out ends as a
    /// budget fault and runs as a Job.
    pub fn holds_memory(&self, memory: Option<u64>) -> bool {
        memory.is_none_or(|m| {
            crate::kube::spec::memory_bytes(&self.memory).is_ok_and(|slot| m <= slot)
        })
    }

    /// The memory limit of a slot that imports `closure` before its request comes.
    pub fn memory_for(&self, closure: &[String]) -> &str {
        if closure.iter().all(|m| m == "Init") {
            &self.memory
        } else {
            &self.library_memory
        }
    }

    /// The most one slot holds against the quotas. A new slot of any kind needs room for the
    /// largest limit. A change of kinds between two readings of the room is counted at the next.
    fn need(&self) -> BTreeMap<String, i64> {
        let bytes = |m: &str| crate::kube::spec::memory_bytes(m).unwrap_or(1 << 30) as i64;
        let memory = bytes(&self.memory);
        let cpu = crate::kube::cluster::amount("cpu", &self.cpu).unwrap_or(500);
        BTreeMap::from([
            ("pods".into(), 1),
            ("count/pods".into(), 1),
            ("requests.memory".into(), memory),
            ("memory".into(), memory),
            ("limits.memory".into(), bytes(&self.library_memory)),
            ("requests.cpu".into(), cpu),
            ("cpu".into(), cpu),
        ])
    }
}

/// What the pods of a pool are: the identity of ADR 0055, decision 3. Two steps share a pool
/// exactly when every field is the same.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct PoolSpec {
    pub role: String,
    pub environment: String,
    pub kernel: Option<String>,
    /// The binary the slot loads before its lease.
    pub binary: Option<String>,
    /// The exact import closure the slot loads before its lease; empty for a self-contained
    /// export.
    pub closure: Vec<String>,
    /// Only a resident export checker has a table pin. Kept out of legacy pool IDs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resident_table: Option<String>,
    /// The verifier image, by digest.
    pub image: String,
    /// The environment's image, by digest, where it has one of its own.
    pub environment_image: Option<String>,
    pub runtime_class: String,
    pub memory: String,
    pub cpu: String,
}

impl PoolSpec {
    /// The pool's id: the first 16 hex digits of the SHA-256 of its canonical JSON.
    pub fn id(&self) -> String {
        let canonical = serde_json::to_vec(&json!({
            "schema": "qed.slot-pool/v1",
            "spec": self,
        }))
        .unwrap_or_default();
        hex::encode(Sha256::digest(&canonical))[..16].to_string()
    }

    fn role_kind(&self) -> Option<RoleKind> {
        RoleKind::parse(&self.role)
    }

    /// The digest of the pool's import closure, which its slots load (`--closure`) and its
    /// requests name; `None` for a self-contained export.
    pub fn closure_digest(&self) -> Option<String> {
        (!self.closure.is_empty()).then(|| {
            let mut h = Sha256::new();
            for module in &self.closure {
                h.update(module.as_bytes());
                h.update(b"\n");
            }
            hex::encode(h.finalize())
        })
    }
}

/// Where slots' pods go and what they run, from the worker's Job settings.
#[derive(Debug, Clone)]
pub struct PodSettings {
    pub namespace: String,
    pub image: String,
    pub environment_images: BTreeMap<String, String>,
    pub runtime_class: String,
    pub pool: (String, String),
    pub priority_class: Option<String>,
    pub pull_secret: Option<String>,
}

impl PodSettings {
    pub fn of(s: &crate::kube::JobSettings) -> PodSettings {
        PodSettings {
            namespace: s.namespace.clone(),
            image: s.image.clone(),
            environment_images: s.environment_images.clone(),
            runtime_class: s.runtime_class.clone(),
            pool: s.pool.clone(),
            priority_class: s.priority_class.clone(),
            pull_secret: s.pull_secret.clone(),
        }
    }
}

/// The pod of a slot of `spec`, named `name`, made by `owner` (docs/verification.md, "Slots").
/// Every rule of a step's pod holds, and the admission policy's rules for slots: one container
/// with `stdin` and `stdinOnce` and no TTY, `restartPolicy: Never`, no volume but the
/// environment's image, no token, no Secret.
pub fn pod(
    settings: &Settings,
    pods: &PodSettings,
    spec: &PoolSpec,
    name: &str,
    owner: &str,
) -> anyhow::Result<Pod> {
    anyhow::ensure!(name.starts_with(NAME_PREFIX), "slot pod {name}");
    let mut command = vec![
        crate::kube::spec::VERIFY_BIN.to_string(),
        "slot".into(),
        "--role".into(),
        spec.role.clone(),
    ];
    if let Some(kernel) = &spec.kernel {
        command.extend(["--kernel".into(), kernel.clone()]);
    }
    if let Some(binary) = &spec.binary {
        command.extend(["--binary".into(), binary.clone()]);
    }
    if let Some(closure) = spec.closure_digest() {
        command.extend(["--closure".into(), closure]);
    }
    if let Some(table) = &spec.resident_table {
        use qed_core::library_replay::{image_sha256, is_sha256};
        let image = spec
            .environment_image
            .as_deref()
            .and_then(image_sha256)
            .ok_or_else(|| anyhow::anyhow!("missing resident image digest"))?;
        anyhow::ensure!(
            !spec.closure.is_empty() && is_sha256(table),
            "missing resident pins"
        );
        command.extend([
            "--mode".into(),
            "resident".into(),
            "--resident".into(),
            json!({"environment":spec.environment,"image_digest":format!("sha256:{image}"),
                "name_table_sha256":table,"imports":spec.closure})
            .to_string(),
        ]);
    }
    let mut mounts = Vec::new();
    let mut volumes = Vec::new();
    if let Some(image) = &spec.environment_image {
        mounts.push(json!({
            "name": "environment",
            "mountPath": crate::config::environment_root(&spec.environment),
            "subPath": format!("opt/env/{}", spec.environment),
            "readOnly": true,
        }));
        volumes.push(json!({
            "name": "environment", "image": {"reference": image, "pullPolicy": "IfNotPresent"}
        }));
    }
    let (key, value) = &pods.pool;
    let labels = json!({
        "app.kubernetes.io/name": SLOT_NAME,
        "app.kubernetes.io/part-of": "qed",
        "qed.so/step": "slot",
        "qed.so/slot-role": spec.role,
        POOL_LABEL: spec.id(),
        OWNER_LABEL: owner,
    });
    let mut pod_spec = json!({
        "restartPolicy": "Never",
        "runtimeClassName": pods.runtime_class,
        "automountServiceAccountToken": false,
        "enableServiceLinks": false,
        "nodeSelector": {key: value},
        "tolerations": [{"key": key, "operator": "Equal", "value": value, "effect": "NoSchedule"}],
        // Beside other slots where there is room. The autoscaler removes no node that holds a bare
        // pod, so slots spread over nodes would keep each of them for as long as a pool is kept.
        "affinity": {"podAffinity": {"preferredDuringSchedulingIgnoredDuringExecution": [{
            "weight": 100,
            "podAffinityTerm": {
                "labelSelector": {"matchLabels": {"app.kubernetes.io/name": SLOT_NAME}},
                "topologyKey": "kubernetes.io/hostname",
            },
        }]}},
        // A ready slot is replaced at its age limit; this is the backstop for a worker that is
        // gone. The admission policy allows 1 to 3600 s, which `Settings::from_vars` keeps.
        "activeDeadlineSeconds": settings.deadline_secs().min(MAX_DEADLINE_SECS),
        "terminationGracePeriodSeconds": 5,
        "securityContext": {"runAsUser": 65534, "runAsGroup": 65534, "runAsNonRoot": true,
            "seccompProfile": {"type": "RuntimeDefault"}},
        "containers": [{
            "name": "slot",
            "image": pods.image,
            "imagePullPolicy": "IfNotPresent",
            "command": command,
            "stdin": true,
            "stdinOnce": true,
            "tty": false,
            "resources": {"requests": {"cpu": spec.cpu, "memory": settings.memory},
                          "limits": {"cpu": "2", "memory": spec.memory}},
            "securityContext": {"allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true,
                "privileged": false, "runAsNonRoot": true, "capabilities": {"drop": ["ALL"]},
                "seccompProfile": {"type": "RuntimeDefault"}},
            "volumeMounts": mounts,
        }],
        "volumes": volumes,
    });
    if spec.resident_table.is_some() {
        pod_spec["containers"][0]["env"] =
            json!([{"name":"QED_EXPORT_CHECKS","value":spec.environment}]);
    }
    if let Some(p) = &pods.priority_class {
        pod_spec["priorityClassName"] = json!(p);
    }
    if let Some(s) = &pods.pull_secret {
        pod_spec["imagePullSecrets"] = json!([{"name": s}]);
    }
    Ok(serde_json::from_value(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": name, "namespace": pods.namespace, "labels": labels},
        "spec": pod_spec,
    }))?)
}

/// Where leases are kept: `slot_leases`, or memory in tests.
#[async_trait]
pub trait Leases: Send + Sync {
    async fn lease(
        &self,
        claim: &Claim,
        pod: &str,
        pool: &str,
        step: &str,
    ) -> anyhow::Result<Option<Lease>>;
    async fn end(&self, claim: &Claim, named: &Named) -> anyhow::Result<bool>;
    async fn void(&self, lease: &Lease) -> anyhow::Result<()>;
}

/// [`Leases`] in Postgres.
pub struct PgLeases(pub sqlx::PgPool);

#[async_trait]
impl Leases for PgLeases {
    async fn lease(
        &self,
        claim: &Claim,
        pod: &str,
        pool: &str,
        step: &str,
    ) -> anyhow::Result<Option<Lease>> {
        slot_leases::lease(&self.0, claim, pod, pool, step).await
    }
    async fn end(&self, claim: &Claim, named: &Named) -> anyhow::Result<bool> {
        slot_leases::end(&self.0, claim, named).await
    }
    async fn void(&self, lease: &Lease) -> anyhow::Result<()> {
        slot_leases::void(&self.0, lease).await
    }
}

/// The claim a step runs under, as the allocator needs it: the job's claim for the lease, and the
/// run's fence, which no longer holds once the worker's lease of the job may have run out.
#[derive(Clone)]
pub struct SlotClaim {
    pub claim: Claim,
    pub fence: Option<Fence>,
}

impl SlotClaim {
    fn holds(&self) -> bool {
        self.fence.as_ref().is_none_or(Fence::holds)
    }
}

/// A step a slot served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Served {
    /// The exit code the API server reported; `None` with `signal` for a command a signal ended.
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub wall_ms: u64,
    pub cpu_ms: u64,
    /// The answer's outputs, as the worker hashed them.
    pub outputs: Vec<(String, Vec<u8>)>,
    /// The step's log: the slot's standard error.
    pub log: Vec<u8>,
    pub log_truncated: bool,
    pub placement: Placement,
}

/// Why a slot did not serve a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unserved {
    /// Nothing was tried: no slot was ready, or slots do not take this step. The step runs as it
    /// would without slots, and its record does not mention slots.
    NotTried(&'static str),
    /// A slot was leased and could not serve: its lease is void and its pod deleted. The step runs
    /// as it would without slots, and its record says why.
    Fault(String),
}

/// A ready slot.
#[derive(Debug, Clone)]
struct Ready {
    pod: String,
    ready_at: Instant,
}

/// What the allocator knows of one pool.
struct PoolState {
    spec: PoolSpec,
    ready: VecDeque<Ready>,
    starting: usize,
    busy: usize,
    /// When steps asked for a slot of the pool, in the last [`DEMAND_WINDOW`].
    asked: VecDeque<Instant>,
    /// The time from a pod's creation to its container running, averaged.
    refill: Option<Duration>,
    /// Kept warm from the start and never idle ([`Slots::keep`]).
    kept: bool,
    /// Its slots in a row that did not become ready, and until when the refill makes none.
    failed: u32,
    retry_at: Option<Instant>,
}

/// The least ready slots of a kept pool: one check uses one, and the next may come before that
/// one's replacement is ready.
const KEPT_READY: usize = 2;

/// How long before its age limit a ready slot no longer counts, so that its replacement is ready
/// when it goes: at least this, or twice the pool's refill time, and at most half the age limit.
const RENEW_AHEAD: Duration = Duration::from_secs(30);

/// What one refill round wants for one pool.
struct Want {
    id: String,
    /// Kept warm ([`Slots::keep`]).
    kept: bool,
    /// The slots it has or is making that will last.
    have: usize,
    /// How many more it should have.
    short: usize,
}

/// How far back the allocator counts steps that asked for a pool.
const DEMAND_WINDOW: Duration = Duration::from_secs(300);

impl PoolState {
    fn new(spec: &PoolSpec) -> PoolState {
        PoolState {
            spec: spec.clone(),
            ready: VecDeque::new(),
            starting: 0,
            busy: 0,
            asked: VecDeque::new(),
            refill: None,
            kept: false,
            failed: 0,
            retry_at: None,
        }
    }

    /// Whether the refill waits after slots of this pool that did not become ready.
    fn backing_off(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|at| now < at)
    }

    /// A slot became ready, or did not: after `n` in a row that did not, the refill waits
    /// 2^(n-1) s, at most 5 minutes, before it makes another. Returns that wait.
    fn refilled(&mut self, ready: bool) -> Option<Duration> {
        self.failed = if ready {
            0
        } else {
            self.failed.saturating_add(1)
        };
        let wait = (!ready)
            .then(|| Duration::from_secs(1u64 << (self.failed - 1).min(9)).min(MAX_BACKOFF));
        self.retry_at = wait.map(|w| Instant::now() + w);
        wait
    }

    fn held(&self) -> usize {
        self.ready.len() + self.starting + self.busy
    }

    fn last_asked(&self) -> Option<Instant> {
        self.asked.back().copied()
    }

    /// The ready slots the pool should have: none once idle; else enough for the steps that ask in
    /// one refill time (ADR 0055, decision 8), and at least `settings.ready`.
    fn target(&self, settings: &Settings, now: Instant) -> usize {
        let idle = Duration::from_secs(settings.idle_secs);
        match self.last_asked() {
            _ if self.kept => {}
            Some(t) if now.duration_since(t) <= idle => {}
            _ => return 0,
        }
        let rate = self.asked.len() as f64 / DEMAND_WINDOW.as_secs_f64();
        let refill = self.refill.unwrap_or(Duration::from_secs(10)).as_secs_f64();
        let wanted = (rate * refill).ceil() as usize;
        wanted
            .max(settings.ready)
            .max(if self.kept { KEPT_READY } else { 0 })
    }

    /// The ready slots of a kept pool that are not about to reach their age limit. In any other
    /// pool each ready slot counts until it retires.
    fn lasting(&self, settings: &Settings, now: Instant) -> usize {
        if !self.kept {
            return self.ready.len();
        }
        let max_age = Duration::from_secs(settings.max_age_secs);
        let ahead = (self.refill.unwrap_or_default() * 2)
            .max(RENEW_AHEAD)
            .min(max_age / 2);
        self.ready
            .iter()
            .filter(|r| now.duration_since(r.ready_at) < max_age - ahead)
            .count()
    }
}

/// The allocator: pools of ready slots, leases, and the attach channel.
pub struct Slots {
    pub settings: Settings,
    pods: PodSettings,
    cluster: Arc<dyn SlotCluster>,
    leases: Arc<dyn Leases>,
    /// The worker process: slots it made carry it as [`OWNER_LABEL`].
    owner: String,
    /// `QED_MAX_RUNS`: the runs whose full room slots always leave. Slots need it set
    /// (`crate::config`): the quotas alone cannot say what running runs will still ask for.
    kept_runs: u32,
    /// The last reading of the room for runs, for `kept_runs`.
    run_room: Mutex<RunRoom>,
    /// Every slot pod this process attached to, or tried to, until it deleted the pod. A slot is
    /// attached at most once: `stdinOnce` closes standard input only when the first attach ends,
    /// so a second attach, also after one that timed out, would write into the same standard
    /// input. A slot whose attach failed or is uncertain is deleted, never attached again.
    attached: Mutex<std::collections::HashSet<String>>,
    /// How long an attach may take to open.
    attach_within: Duration,
    /// [`INPUT_BUFFER_BYTES`], in KiB, and how long a step waits for its share.
    buffers: Arc<tokio::sync::Semaphore>,
    input_wait: Duration,
    pools: Mutex<HashMap<String, PoolState>>,
    wake: Notify,
}

/// The room for runs as the worker last read it (`crate::room::room`), with the slots this process
/// held then: slots it made since are not in the reading yet.
#[derive(Debug, Clone, Default)]
enum RunRoom {
    #[default]
    Unread,
    Read {
        room: Option<crate::room::Room>,
        held: usize,
    },
}

impl Slots {
    pub fn new(
        settings: Settings,
        pods: PodSettings,
        cluster: Arc<dyn SlotCluster>,
        leases: Arc<dyn Leases>,
        kept_runs: u32,
    ) -> Slots {
        metrics::describe();
        Slots {
            settings,
            pods,
            cluster,
            leases,
            owner: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(),
            kept_runs,
            run_room: Mutex::new(RunRoom::Unread),
            attached: Mutex::new(std::collections::HashSet::new()),
            attach_within: ATTACH_WITHIN,
            buffers: Arc::new(tokio::sync::Semaphore::new(
                (INPUT_BUFFER_BYTES >> 10) as usize,
            )),
            input_wait: INPUT_WAIT,
            pools: Mutex::new(HashMap::new()),
            wake: Notify::new(),
        }
    }

    /// A reading of the room for runs (`crate::room::room`); slots count in it as left behind.
    /// Slots leave room for `kept_runs` runs at all times, each with its full need, running ones
    /// included: a slot is made only where the last reading, with this slot and those made since,
    /// still holds that many, and ready slots go while it holds fewer.
    pub fn note_room(&self, room: Option<crate::room::Room>) {
        let held = self.pools().values().map(PoolState::held).sum();
        *self.run_room.lock().unwrap_or_else(|e| e.into_inner()) = RunRoom::Read { room, held };
    }

    /// Whether `more` slots beyond those held now leave room for the kept runs, and whether the
    /// slots held now already take some of it. Before the first reading nothing is made.
    fn kept_room(&self, kept: u32, held_now: usize, more: usize) -> (bool, bool) {
        let reading = self
            .run_room
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let RunRoom::Read { room, held } = reading else {
            return (false, false);
        };
        // No quota limits a run: slots take nothing runs need.
        let Some(room) = room else {
            return (true, false);
        };
        let slot = self.settings.need();
        // Slots made since the reading take more; slots gone since give back.
        let since = held_now as i64 - held as i64;
        let runs_with = |extra: i64| {
            room.by_resource
                .iter()
                .map(|(k, r)| {
                    let taken = slot.get(k).copied().unwrap_or(0) * extra;
                    ((r.hard - r.left_behind - taken).max(0) / r.need.max(1)) as u64
                })
                .min()
                .unwrap_or(u64::MAX)
        };
        (
            runs_with(since + more as i64) >= u64::from(kept),
            runs_with(since) < u64::from(kept),
        )
    }

    /// The pool a plan's step takes a slot of.
    pub fn pool_of(&self, plan: &Plan) -> PoolSpec {
        let kernel = plan.role == RoleKind::Kernel;
        PoolSpec {
            role: plan.role.as_str().into(),
            environment: plan.environment.clone(),
            kernel: kernel.then(|| plan.kernel.clone()),
            binary: kernel.then(|| plan.argv.first().cloned()).flatten(),
            closure: Vec::new(),
            resident_table: None,
            image: self.pods.image.clone(),
            environment_image: self.pods.environment_images.get(&plan.environment).cloned(),
            runtime_class: self.pods.runtime_class.clone(),
            memory: self.settings.memory.clone(),
            cpu: self.settings.cpu.clone(),
        }
    }

    fn pools(&self) -> std::sync::MutexGuard<'_, HashMap<String, PoolState>> {
        self.pools.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take a ready slot. Resident demand was counted at lane selection. `None` when none is ready.
    fn take(&self, spec: &PoolSpec) -> Option<Ready> {
        self.demand(spec, true, spec.resident_table.is_none()).1
    }

    /// Register the operator-selected pool without taking a partial set of kernels.
    pub(crate) fn demand_resident(&self, spec: &PoolSpec) -> bool {
        spec.resident_table.is_some() && self.demand(spec, false, true).0
    }

    /// Keep `spec`'s pool warm for as long as the worker runs: ready before its first step, never
    /// idle, and each slot replaced before its age retires it. For pools the operator chose.
    pub(crate) fn keep(&self, spec: &PoolSpec) {
        self.pools()
            .entry(spec.id())
            .or_insert_with(|| PoolState::new(spec))
            .kept = true;
        self.wake.notify_one();
    }

    /// Recheck a pool without counting the same request again: a check that waits asks many times
    /// and still needs one slot.
    pub(crate) fn resident_ready(&self, spec: &PoolSpec) -> bool {
        spec.resident_table.is_some() && self.demand(spec, false, false).0
    }

    fn demand(&self, spec: &PoolSpec, take: bool, count: bool) -> (bool, Option<Ready>) {
        let id = spec.id();
        let max_age = Duration::from_secs(self.settings.max_age_secs);
        let now = Instant::now();
        let mut pools = self.pools();
        let pool = pools
            .entry(id.clone())
            .or_insert_with(|| PoolState::new(spec));
        if count {
            pool.asked.push_back(now);
        }
        while pool
            .asked
            .front()
            .is_some_and(|t| now.duration_since(*t) > DEMAND_WINDOW)
        {
            pool.asked.pop_front();
        }
        // The newest first: the oldest are the next to reach their age, and one past it is the
        // refill's to retire.
        let available = pool
            .ready
            .back()
            .is_some_and(|r| now.duration_since(r.ready_at) < max_age);
        let taken = match take.then(|| pool.ready.pop_back()).flatten() {
            Some(r) if now.duration_since(r.ready_at) < max_age => Some(r),
            Some(r) => {
                pool.ready.push_back(r);
                None
            }
            None => None,
        };
        if taken.is_some() {
            pool.busy += 1;
        }
        metrics::ready(&spec.role, &id, pool.ready.len());
        drop(pools);
        // Only a new request or a taken slot changes what the refill should make.
        if count || taken.is_some() {
            self.wake.notify_one();
        }
        (available, taken)
    }

    /// A slot of `spec`'s pool is done with: its pod goes.
    fn release(self: &Arc<Self>, spec: &PoolSpec, pod: String) {
        let id = spec.id();
        if let Some(pool) = self.pools().get_mut(&id) {
            pool.busy = pool.busy.saturating_sub(1);
        }
        let me = self.clone();
        tokio::spawn(async move {
            me.delete(&pod, None).await;
            me.wake.notify_one();
        });
    }

    /// Serve the step of `plan` in a ready slot, under `claim`. The caller runs the step as it
    /// would without slots when this returns [`Unserved`].
    pub async fn run(self: &Arc<Self>, claim: &SlotClaim, plan: &Plan) -> Result<Served, Unserved> {
        self.run_in(claim, plan, self.pool_of(plan)).await
    }

    pub(crate) async fn run_in(
        self: &Arc<Self>,
        claim: &SlotClaim,
        plan: &Plan,
        spec: PoolSpec,
    ) -> Result<Served, Unserved> {
        let mut expected = self.pool_of(plan);
        expected.resident_table = spec.resident_table.clone();
        expected.closure = spec.closure.clone();
        expected.memory = self.settings.memory_for(&expected.closure).to_owned();
        if expected != spec || spec.resident_table.is_some() != !spec.closure.is_empty() {
            return Err(Unserved::NotTried("pool mismatch"));
        }
        let role = plan.role;
        if !self.settings.environments.contains(&plan.environment) {
            return Err(Unserved::NotTried("environment"));
        }
        if plan.argv.is_empty() {
            return Err(Unserved::NotTried("plan"));
        }
        let caps = role.caps();
        // Sizes only: nothing is read before a slot waits for it.
        let most = caps.input_bytes.min(self.settings.input_bytes);
        match input_bytes(plan).await {
            Ok(total) if total <= most => {}
            Ok(_) => {
                metrics::lease(role, "too_large");
                return Err(Unserved::NotTried("size"));
            }
            Err(e) => {
                tracing::warn!(error = %e, "a slot plan's inputs could not be read");
                return Err(Unserved::NotTried("inputs"));
            }
        }
        if !claim.holds() {
            return Err(Unserved::NotTried("fence"));
        }
        // This step's share of the input bytes the worker holds for slots.
        let in_memory: u64 = plan
            .inputs
            .iter()
            .map(|i| match &i.source {
                PlanSource::Bytes(b) => b.len() as u64,
                PlanSource::File(_) => 0,
            })
            .sum();
        let share = in_memory + frame::MAX_FRAME as u64;
        let kib = share.div_ceil(1024).min(INPUT_BUFFER_BYTES >> 10) as u32;
        let _held = match tokio::time::timeout(
            self.input_wait,
            self.buffers.clone().acquire_many_owned(kib),
        )
        .await
        {
            Ok(Ok(permit)) => permit,
            _ => {
                metrics::lease(role, "busy");
                return Err(Unserved::NotTried("busy"));
            }
        };
        let Some(ready) = self.take(&spec) else {
            metrics::lease(role, "none_ready");
            return Err(Unserved::NotTried("none ready"));
        };
        // Hashed one frame at a time, now that a slot waits; read again the same way to send.
        let inputs = match input_metas(plan).await {
            Ok(m) if m.iter().map(|m| m.bytes).sum::<u64>() <= most => m,
            Ok(_) => {
                self.untake(&spec, ready);
                metrics::lease(role, "too_large");
                return Err(Unserved::NotTried("size"));
            }
            Err(e) => {
                self.untake(&spec, ready);
                tracing::warn!(error = %e, "a slot plan's inputs could not be read");
                return Err(Unserved::NotTried("inputs"));
            }
        };
        let pool_id = spec.id();
        let lease = match self
            .leases
            .lease(&claim.claim, &ready.pod, &pool_id, &plan.step)
            .await
        {
            Ok(Some(lease)) => lease,
            Ok(None) => {
                self.release(&spec, ready.pod);
                metrics::lease(role, "claim_lost");
                return Err(Unserved::Fault("the claim no longer holds the job".into()));
            }
            Err(e) => {
                self.release(&spec, ready.pod);
                metrics::lease(role, "fault");
                metrics::fault(role, "lease");
                return Err(Unserved::Fault(format!(
                    "the slot could not be leased: {e:#}"
                )));
            }
        };
        let served = self.serve(claim, plan, &spec, &ready, lease, inputs).await;
        if served.is_err() {
            // Best effort: a lease that is not ended is never recorded either.
            if let Err(e) = self.leases.void(&lease).await {
                tracing::warn!(lease = %lease.id, error = %e, "a faulted slot's lease stays leased");
            }
        }
        self.release(&spec, ready.pod.clone());
        match served {
            Ok(s) => {
                metrics::lease(role, "served");
                Ok(s)
            }
            Err((label, why)) => {
                metrics::lease(role, label);
                if label == "fault" {
                    tracing::warn!(pod = %ready.pod, %why, "a slot faulted; the step runs as a Job");
                }
                Err(Unserved::Fault(why))
            }
        }
    }

    /// Attach to a leased slot, write its request, read its answer and its exit.
    async fn serve(
        &self,
        claim: &SlotClaim,
        plan: &Plan,
        spec: &PoolSpec,
        ready: &Ready,
        lease: Lease,
        inputs: Vec<InputMeta>,
    ) -> Result<Served, (&'static str, String)> {
        let role = plan.role;
        let caps = role.caps();
        let fault = |why: &'static str, detail: String| {
            metrics::fault(role, why);
            ("fault", detail)
        };
        let key = LeaseKey::generate().map_err(|e| fault("key", format!("{e:#}")))?;
        let header = Header {
            schema: frame::SCHEMA.into(),
            lease: lease.id,
            generation: lease.generation,
            role: role.as_str().into(),
            kernel: spec.kernel.clone(),
            closure: spec.closure_digest(),
            argv: plan.argv.clone(),
            env: plan.env.clone(),
            timeout_secs: self.settings.wall_secs,
            cpu_secs: self.settings.cpu_secs,
            inputs: inputs.clone(),
        };
        let head =
            frame::request_head(&header, &key).map_err(|e| fault("request", format!("{e:#}")))?;
        let ready_ms = ready.ready_at.elapsed().as_millis() as u64;
        // At most one attach per slot, ever, whatever happened to an earlier one (see
        // `Slots::attached`). The caller deletes the slot on any fault.
        let first = self
            .attached
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ready.pod.clone());
        if !first {
            return Err(fault(
                "attach",
                format!("slot {} was attached before; it is deleted", ready.pod),
            ));
        }
        let attached_at = Instant::now();
        let Attached {
            mut stdin,
            stdout,
            stderr,
            hold,
        } = tokio::time::timeout(self.attach_within, self.cluster.attach(&ready.pod))
            .await
            .map_err(|_| {
                fault(
                    "attach",
                    format!(
                        "the attach did not open in {} s; the slot is deleted",
                        self.attach_within.as_secs_f64()
                    ),
                )
            })?
            .map_err(|e| fault("attach", format!("the attach failed: {e:#}")))?;
        // Standard input stays open until the answer is read: the slot reads up to the end frame
        // and needs no end of input, and closing it early would end the whole attach where the API
        // server has no stream close (`v4.channel.k8s.io`), before the answer came.
        let write = async move {
            stdin.write_all(&head).await?;
            write_inputs(&mut stdin, plan, &inputs).await?;
            stdin.write_all(&frame::request_end()).await?;
            stdin.flush().await?;
            Ok::<_, std::io::Error>(stdin)
        };
        let reader = Mutex::new(AnswerReader::new(&key, lease.id, lease.generation, caps));
        let result_at: Mutex<Option<Instant>> = Mutex::new(None);
        let read_answer = cluster::read_capped(stdout, AnswerReader::most_bytes(&caps), |chunk| {
            let mut r = reader.lock().unwrap_or_else(|e| e.into_inner());
            r.push(chunk).map_err(anyhow::Error::from)?;
            if r.done() {
                result_at
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_or_insert_with(Instant::now);
            }
            Ok(())
        });
        let log = Mutex::new(Vec::new());
        let log_cap = caps.log_bytes + 4096;
        let log_truncated = Mutex::new(false);
        let read_log = cluster::read_capped(stderr, u64::MAX, |chunk| {
            let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
            let room = (log_cap as usize).saturating_sub(log.len());
            log.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if chunk.len() > room {
                *log_truncated.lock().unwrap_or_else(|e| e.into_inner()) = true;
            }
            Ok(())
        });
        let within = Duration::from_secs(self.settings.wall_secs + 30);
        let streams =
            tokio::time::timeout(within, async { tokio::join!(write, read_answer, read_log) })
                .await;
        drop(hold);
        let (written, answered, logged) = streams.map_err(|_| {
            fault(
                "deadline",
                format!("the slot did not answer in {} s", within.as_secs()),
            )
        })?;
        drop(
            written
                .map_err(|e| fault("stdin", format!("the request could not be written: {e}")))?,
        );
        answered.map_err(|e| fault("answer", format!("the answer was refused: {e:#}")))?;
        logged.map_err(|e| fault("log", format!("the log could not be read: {e:#}")))?;
        let answer = reader
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .finish()
            .map_err(|e| fault(e.label(), format!("the answer was refused: {e}")))?;
        let result_at = result_at
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .unwrap_or_else(Instant::now);
        let round_trip = result_at.duration_since(attached_at);
        // The exit code is the API server's; the result frame has to agree with it.
        let exit = self
            .cluster
            .ended(&ready.pod, Duration::from_secs(60))
            .await
            .map_err(|e| fault("watch", format!("the slot's end was not seen: {e:#}")))?;
        let exit_to_watch = result_at.elapsed();
        metrics::observe(role, round_trip, exit_to_watch);
        if let Some(why) = &answer.result.fault {
            return Err(fault("slot", format!("the slot could not serve: {why}")));
        }
        if exit.code != answer.result.exit_status() {
            return Err(fault(
                "exit",
                format!(
                    "the slot exited with {} and its answer says {}",
                    exit.code,
                    answer.result.exit_status()
                ),
            ));
        }
        if exit.reason.as_deref() == Some("OOMKilled") {
            return Err(("budget", "the slot ran out of its memory".into()));
        }
        if answer.result.budget {
            return Err((
                "budget",
                "the command reached the slot's CPU or wall limit".into(),
            ));
        }
        // A slot gives no writable scratch, no environment beyond the plan's and no working
        // directory but `/`: a command that needed one ends non-zero for that alone. Only an
        // accept is taken from a slot; any other end runs the step as a Job, whose verdict counts.
        let resident_end = spec.resident_table.is_some()
            && matches!(
                (answer.result.exit_code, answer.result.timed_out),
                (Some(0 | 1), false) | (Some(124), true)
            );
        if answer.result.signal.is_some()
            || (spec.resident_table.is_some() && !resident_end)
            || (spec.resident_table.is_none() && answer.result.exit_code != Some(0))
        {
            return Err((
                "not_zero",
                format!(
                    "the command ended with {} in the slot; the step runs as a Job",
                    answer.result.exit_status()
                ),
            ));
        }
        if !claim.holds() {
            return Err(("claim_lost", "the run's fence no longer holds".into()));
        }
        let named = Named {
            lease,
            step: plan.step.clone(),
            pod: ready.pod.clone(),
        };
        match self.leases.end(&claim.claim, &named).await {
            Ok(true) => {}
            Ok(false) => return Err(("claim_lost", "the lease no longer holds".into())),
            Err(e) => {
                return Err(fault(
                    "lease",
                    format!("the lease could not be ended: {e:#}"),
                ));
            }
        }
        let log = log.into_inner().unwrap_or_else(|e| e.into_inner());
        Ok(Served {
            exit_code: answer.result.exit_code,
            signal: answer.result.signal,
            wall_ms: answer.result.wall_ms,
            cpu_ms: answer.result.cpu_ms,
            outputs: answer.outputs,
            log,
            log_truncated: answer.result.log_truncated
                || log_truncated
                    .into_inner()
                    .unwrap_or_else(|e| e.into_inner()),
            placement: Placement {
                sandbox: format!("slot:{}", spec.runtime_class),
                role: spec.role.clone(),
                pool: spec.id(),
                pod: ready.pod.clone(),
                lease: lease.id,
                generation: lease.generation,
                ready_ms,
                attach_ms: round_trip.as_millis() as u64,
                exit_to_watch_ms: exit_to_watch.as_millis() as u64,
            },
        })
    }

    /// Keep the pools at their targets until `stop`: replace slots past their age, retire ready
    /// slots when runs need the room, make new ones where the quotas leave a run's room besides,
    /// and delete abandoned slot pods once their owner can no longer use them.
    pub async fn refill_loop(self: Arc<Self>, mut stop: tokio::sync::watch::Receiver<bool>) {
        if !self.settings.on() {
            return;
        }
        loop {
            if let Err(e) = self.refill_once().await {
                tracing::warn!(error = %e, "slot refill");
            }
            tokio::select! {
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(REFILL_EVERY) => {}
                _ = stop.changed() => return,
            }
            if *stop.borrow() {
                return;
            }
        }
    }

    /// Delete every slot pod this process made, for a worker that stops once its steps ended:
    /// ready slots would otherwise hold quota until their deadline. A later refill deletes
    /// any left behind once their deadline passes.
    pub async fn clear(&self) {
        for pool in self.pools().values_mut() {
            pool.ready.clear();
        }
        let listed = match self.cluster.list().await {
            Ok(listed) => listed,
            Err(e) => {
                tracing::warn!(error = %e, "the slot pods could not be listed at the stop");
                return;
            }
        };
        for p in listed {
            if p.owner.as_deref() == Some(self.owner.as_str()) {
                self.delete(&p.name, None).await;
            }
        }
    }

    /// One round of the refill.
    pub async fn refill_once(self: &Arc<Self>) -> anyhow::Result<()> {
        let now = Instant::now();
        let max_age = Duration::from_secs(self.settings.max_age_secs);
        let listed = self.cluster.list().await?;
        let mut gone = Vec::new();
        let mut ended_here = std::collections::HashSet::new();
        for p in &listed {
            // A draining worker can still be reading the exit even of a terminal pod. Its
            // pending timeout is unknown, and the pod's own deadline counts from start, not
            // creation. A slot that never starts still needs a bound.
            let ours = p.owner.as_deref() == Some(self.owner.as_str());
            let pending = if ours {
                self.settings.pending_secs
            } else {
                MAX_PENDING_SECS
            };
            let expired = if p.phase == "Pending" {
                p.age_secs > pending
            } else {
                // A late start moves the deadline out even if the create reply was delayed.
                let active = p
                    .active_secs
                    .unwrap_or_else(|| p.age_secs.saturating_sub(pending));
                active > p.deadline_secs
            };
            if expired {
                gone.push(p);
            } else if ours && matches!(p.phase.as_str(), "Succeeded" | "Failed") {
                ended_here.insert(p.name.clone());
            }
        }
        // Ready slots past their age, and pools no step asked for lately.
        let (mut retire, mut plans) = {
            let mut pools = self.pools();
            let mut retire = Vec::new();
            let mut plans = Vec::new();
            // Another pool's failures hold no pool back, but while a kept one waits to try again
            // the others do not take its room.
            let kept_waits = pools.values().any(|p| p.kept && p.backing_off(now));
            for (id, pool) in pools.iter_mut() {
                // A ready slot that ended serves nothing.
                let (dead, alive): (Vec<Ready>, Vec<Ready>) = pool
                    .ready
                    .drain(..)
                    .partition(|r| ended_here.contains(&r.pod));
                pool.ready = alive.into();
                retire.extend(dead.into_iter().map(|r| r.pod));
                while pool
                    .ready
                    .front()
                    .is_some_and(|r| now.duration_since(r.ready_at) >= max_age)
                {
                    if let Some(r) = pool.ready.pop_front() {
                        retire.push(r.pod);
                    }
                }
                let target = pool.target(&self.settings, now);
                // The oldest go first, and one about to retire stays until as many as the pool
                // should have will outlast it.
                while pool.lasting(&self.settings, now) > target
                    || (pool.ready.len() > target && pool.lasting(&self.settings, now) >= target)
                {
                    let Some(r) = pool.ready.pop_front() else {
                        break;
                    };
                    retire.push(r.pod);
                }
                let have = pool.lasting(&self.settings, now) + pool.starting;
                let waits = pool.backing_off(now) || (kept_waits && !pool.kept);
                plans.push(Want {
                    id: id.clone(),
                    kept: pool.kept,
                    have,
                    short: if waits {
                        0
                    } else {
                        target.saturating_sub(have)
                    },
                });
                metrics::ready(&pool.spec.role, id, pool.ready.len());
            }
            (retire, plans)
        };
        // Room: what the quotas leave after this round's deletions is read again next round.
        let quotas = self.cluster.quotas().await.unwrap_or_default();
        let free = free_of(&quotas);
        let slot = self.settings.need();
        let held_now: usize = self.pools().values().map(PoolState::held).sum();
        // The kept runs' room, from the last reading.
        let kept = self.kept_runs;
        let pressed = self.kept_room(kept, held_now, 0).1;
        if pressed {
            // Runs need the room: one ready slot goes each round, from the pool with the most,
            // and from a kept pool only when no other has one.
            let mut pools = self.pools();
            if let Some(pool) = pools
                .values_mut()
                .filter(|p| !p.ready.is_empty())
                .max_by_key(|p| (!p.kept, p.ready.len()))
                && let Some(r) = pool.ready.pop_front()
            {
                retire.push(r.pod);
            }
        }
        for pod in retire {
            self.delete(&pod, None).await;
        }
        for pod in gone {
            // A pending pod may have started since the list. Reconsider a changed pod next round.
            self.delete(&pod.name, Some(&pod.version)).await;
        }
        if pressed {
            return Ok(());
        }
        let mut free = free;
        let mut held = held_now;
        // Kept pools first, since the worker's own bound may leave no slot for the others. Then
        // the pool with the fewest: a check needs a slot of each kernel's pool, so one pool must
        // not take the room of the other.
        while let Some(want) = plans
            .iter_mut()
            .filter(|w| w.short > 0)
            .min_by(|a, b| (!a.kept, a.have, &a.id).cmp(&(!b.kept, b.have, &b.id)))
        {
            // A new slot only where the quotas have room for it now, where the last reading
            // of the room still holds `QED_MAX_RUNS` runs with it, running ones at their full
            // need (ADR 0018, decision 4), and within the worker's own bound.
            let room = slot
                .iter()
                .all(|(k, need)| free.get(k).is_none_or(|f| f >= need))
                && self.kept_room(kept, held_now, held - held_now + 1).0;
            if !room || held >= self.settings.max {
                self.renew_in_place(&plans).await;
                return Ok(());
            }
            for (k, need) in &slot {
                if let Some(f) = free.get_mut(k) {
                    *f -= need;
                }
            }
            held += 1;
            want.have += 1;
            want.short -= 1;
            self.start(&want.id);
        }
        Ok(())
    }

    /// With no room for a replacement beside them, kept pools give up the oldest slot that is
    /// about to reach its age limit, one a round and never their last ready one. The next round
    /// makes its replacement, so the slots of a pool never all go at once.
    async fn renew_in_place(&self, wants: &[Want]) {
        let now = Instant::now();
        let oldest: Vec<String> = {
            let mut pools = self.pools();
            wants
                .iter()
                .filter(|w| w.kept && w.short > 0)
                .filter_map(|w| {
                    let pool = pools.get_mut(&w.id)?;
                    let old = pool.ready.len() > pool.lasting(&self.settings, now);
                    let r = (old && pool.ready.len() > 1).then(|| pool.ready.pop_front())??;
                    metrics::ready(&pool.spec.role, &w.id, pool.ready.len());
                    Some(r.pod)
                })
                .collect()
        };
        if oldest.is_empty() {
            return;
        }
        for pod in oldest {
            self.delete(&pod, None).await;
        }
        self.wake.notify_one();
    }

    /// Make one slot of pool `id` and put it in the ready queue once its role has prepared.
    fn start(self: &Arc<Self>, id: &str) {
        let spec = {
            let mut pools = self.pools();
            let Some(pool) = pools.get_mut(id) else {
                return;
            };
            pool.starting += 1;
            pool.spec.clone()
        };
        let me = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            let name = format!(
                "{NAME_PREFIX}{}",
                &uuid::Uuid::new_v4().simple().to_string()[..16]
            );
            let made = Instant::now();
            let ready = async {
                let pod = pod(&me.settings, &me.pods, &spec, &name, &me.owner)?;
                me.cluster.create(&pod).await?;
                me.cluster
                    .running(&name, Duration::from_secs(me.settings.pending_secs))
                    .await
            }
            .await;
            let role = spec.role_kind().unwrap_or(RoleKind::Kernel);
            let (failed, wait) = {
                let mut pools = me.pools();
                let pool = pools.get_mut(&id);
                match (pool, ready) {
                    (Some(pool), Ok(())) => {
                        pool.starting = pool.starting.saturating_sub(1);
                        let took = made.elapsed();
                        metrics::refilled(role, took);
                        pool.refill = Some(match pool.refill {
                            Some(r) => (r * 3 + took) / 4,
                            None => took,
                        });
                        pool.ready.push_back(Ready {
                            pod: name.clone(),
                            ready_at: Instant::now(),
                        });
                        metrics::ready(&spec.role, &id, pool.ready.len());
                        pool.refilled(true);
                        (None, None)
                    }
                    (pool, result) => {
                        let wait = pool.and_then(|pool| {
                            pool.starting = pool.starting.saturating_sub(1);
                            pool.refilled(false)
                        });
                        let why = result.err().map(|e| format!("{e:#}")).unwrap_or_default();
                        (Some(why), wait)
                    }
                }
            };
            if failed.is_none() {
                // A slot that waited for this one to be ready may retire now.
                me.wake.notify_one();
            }
            if let Some(why) = failed {
                metrics::fault(role, "refill");
                tracing::warn!(pod = %name, error = %why, "a slot did not become ready");
                me.delete(&name, None).await;
                // Try again when the wait ends, not at the refill's next look.
                if let Some(wait) = wait.filter(|w| *w < REFILL_EVERY) {
                    tokio::time::sleep(wait).await;
                    me.wake.notify_one();
                }
            }
        });
    }

    /// Put back a slot taken for a step that then did not lease it: it was neither leased nor
    /// attached, so it is as ready as before.
    fn untake(&self, spec: &PoolSpec, ready: Ready) {
        if let Some(pool) = self.pools().get_mut(&spec.id()) {
            pool.busy = pool.busy.saturating_sub(1);
            pool.ready.push_back(ready);
        }
    }

    /// Delete slot pod `pod`. Once it is gone it can be attached to by no one, and this process
    /// forgets that it attached to it.
    async fn delete(&self, pod: &str, version: Option<&str>) {
        match self.cluster.delete(pod, version).await {
            Ok(()) => {
                self.attached
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(pod);
            }
            Err(e) => {
                tracing::warn!(%pod, error = %e, "a slot could not be deleted; the refill tries again")
            }
        }
    }

    /// How long an attach may take to open, for tests.
    #[cfg(test)]
    fn attach_within(mut self, within: Duration) -> Slots {
        self.attach_within = within;
        self
    }

    /// How long a step waits for its share of the input bytes, for tests.
    #[cfg(test)]
    fn input_wait(mut self, wait: Duration) -> Slots {
        self.input_wait = wait;
        self
    }

    /// Hold `kib` KiB of the input bytes until the permit drops, for tests.
    #[cfg(test)]
    async fn hold_input(&self, kib: u32) -> tokio::sync::OwnedSemaphorePermit {
        self.buffers
            .clone()
            .acquire_many_owned(kib)
            .await
            .expect("the semaphore stays open")
    }

    /// Put `pod` back in `spec`'s ready queue as if it were new: what no path of the allocator
    /// does, for the test that a slot is never attached twice.
    #[cfg(test)]
    fn put_back(&self, spec: &PoolSpec, pod: &str) {
        if let Some(pool) = self.pools().get_mut(&spec.id()) {
            pool.ready.push_back(Ready {
                pod: pod.to_string(),
                ready_at: Instant::now(),
            });
        }
    }

    /// The ready slots of every pool, for tests and the metrics.
    pub fn ready_count(&self) -> usize {
        self.pools().values().map(|p| p.ready.len()).sum()
    }

    /// Ready slots of `spec`'s pool.
    #[cfg(test)]
    fn ready_in(&self, spec: &PoolSpec) -> usize {
        self.pools().get(&spec.id()).map_or(0, |p| p.ready.len())
    }
}

/// What each quota resource has free: the least over the quotas that limit it.
fn free_of(quotas: &[Quota]) -> BTreeMap<String, i64> {
    let mut free: BTreeMap<String, i64> = BTreeMap::new();
    for q in quotas {
        for (k, hard) in &q.hard {
            let left = hard - q.used.get(k).copied().unwrap_or(0);
            free.entry(k.clone())
                .and_modify(|f| *f = (*f).min(left))
                .or_insert(left);
        }
    }
    free
}

/// The runs slots leave room for: `QED_MAX_RUNS`, which slots need. Without it a slot could take
/// room a running run still asks for, and that run would find none (`crate::room`).
pub fn kept_runs(settings: &Settings, max_runs: Option<u32>) -> anyhow::Result<u32> {
    match max_runs {
        Some(runs) => Ok(runs),
        None if settings.on() => anyhow::bail!(
            "QED_SLOT_ENVIRONMENTS and QED_SLOT_SHARE turn slots on: set QED_MAX_RUNS too, so \
             that slots leave room for that many runs (docs/operations.md, \"Slots\")"
        ),
        None => Ok(0),
    }
}

/// The bytes of a plan's inputs, from their sizes alone.
async fn input_bytes(plan: &Plan) -> std::io::Result<u64> {
    let mut total = 0u64;
    for input in &plan.inputs {
        total += match &input.source {
            PlanSource::Bytes(b) => b.len() as u64,
            PlanSource::File(path) => tokio::fs::metadata(path).await?.len(),
        };
    }
    Ok(total)
}

/// Read from `r` until `buf` is full or the input ends; the bytes read.
async fn fill(
    r: &mut (impl tokio::io::AsyncRead + Unpin),
    buf: &mut [u8],
) -> std::io::Result<usize> {
    use tokio::io::AsyncReadExt;
    let mut at = 0;
    while at < buf.len() {
        match r.read(&mut buf[at..]).await? {
            0 => break,
            n => at += n,
        }
    }
    Ok(at)
}

/// A plan's inputs as the request header names them: each file read and hashed one frame at a
/// time.
async fn input_metas(plan: &Plan) -> std::io::Result<Vec<InputMeta>> {
    let mut buf = Vec::new();
    let mut out = Vec::with_capacity(plan.inputs.len());
    for input in &plan.inputs {
        let (bytes, sha256) = match &input.source {
            PlanSource::Bytes(b) => (b.len() as u64, Sha256::digest(b)),
            PlanSource::File(path) => {
                buf.resize(frame::MAX_FRAME, 0);
                let mut f = tokio::fs::File::open(path).await?;
                let mut hash = Sha256::new();
                let mut bytes = 0u64;
                loop {
                    let n = fill(&mut f, &mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&buf[..n]);
                    bytes += n as u64;
                }
                (bytes, hash.finalize())
            }
        };
        out.push(InputMeta {
            name: input.name.clone(),
            bytes,
            sha256: hex::encode(sha256),
            template: input.template,
        });
    }
    Ok(out)
}

/// Write `plan`'s inputs to `w` as the request's input frames, each file read again one frame at
/// a time and cut at the length its header named. A file that changed since it was hashed makes
/// the slot refuse the request. Returns the most bytes of a file it held at once: one frame.
async fn write_inputs(
    w: &mut (impl tokio::io::AsyncWrite + Unpin),
    plan: &Plan,
    metas: &[InputMeta],
) -> std::io::Result<usize> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = Vec::new();
    let mut held = 0;
    for (input, meta) in plan.inputs.iter().zip(metas) {
        match &input.source {
            PlanSource::Bytes(b) => {
                for chunk in b.chunks(frame::MAX_FRAME) {
                    w.write_all(&frame::input_head(chunk.len())).await?;
                    w.write_all(chunk).await?;
                }
            }
            PlanSource::File(path) => {
                buf.resize(frame::MAX_FRAME, 0);
                let mut f = tokio::fs::File::open(path).await?.take(meta.bytes);
                let mut left = meta.bytes;
                while left > 0 {
                    let want = (left as usize).min(frame::MAX_FRAME);
                    let n = fill(&mut f, &mut buf[..want]).await?;
                    if n == 0 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            format!("input {} ended early", meta.name),
                        ));
                    }
                    held = held.max(n);
                    w.write_all(&frame::input_head(n)).await?;
                    w.write_all(&buf[..n]).await?;
                    left -= n as u64;
                }
            }
        }
    }
    Ok(held)
}

/// The slot leases a run's steps name (`outputs.slot`), each with the step that names it and the
/// pod it says served it, which its record needs recorded. A step whose `outputs.slot` is not a
/// placement stops the record.
pub fn leases_of(steps: &[qed_core::run::StepRecord]) -> anyhow::Result<Vec<Named>> {
    steps
        .iter()
        .filter_map(|s| s.outputs.get("slot").map(|v| (s, v)))
        .map(|(s, v)| {
            let p: Placement = serde_json::from_value(v.clone()).map_err(|e| {
                anyhow::anyhow!("step {} names a slot it does not place: {e}", s.name)
            })?;
            Ok(Named {
                lease: Lease {
                    id: p.lease,
                    generation: p.generation,
                },
                step: s.name.clone(),
                pod: p.pod,
            })
        })
        .collect()
}

/// The run directory a plan's file inputs are in, for the executor's checks.
pub fn plan_paths(plan: &Plan) -> Vec<PathBuf> {
    plan.inputs
        .iter()
        .filter_map(|i| match &i.source {
            PlanSource::File(p) => Some(p.clone()),
            PlanSource::Bytes(_) => None,
        })
        .collect()
}
