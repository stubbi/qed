//! The Kubernetes objects of a run: its volume, one Job per step, and the `collect` Jobs that move
//! its files. Each fits stubbi/cloud's rules for namespace `qed-verify` (deploy/apps/qed/verify.yaml):
//! RuntimeClass `gvisor-qed` on the QED Lean pool, no service account token, no Secret in a volume
//! or the environment (a pull secret is for the kubelet alone), only emptyDir, claimed volumes,
//! and the pinned environment image referenced by the step,
//! the pinned verifier image, and a `qed.so/step` label.

use anyhow::Context as _;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{
    Affinity, NodeAffinity, NodeSelector, NodeSelectorRequirement, NodeSelectorTerm,
    PersistentVolumeClaim, PreferredSchedulingTerm,
};
use qed_verify::local::{Command, Stage};
use qed_verify::transfer::rel_under;
use serde_json::{Value, json};

/// Where the verifier image has `qed-verify` (deploy/verify/Dockerfile).
pub const VERIFY_BIN: &str = "/usr/local/bin/qed-verify";
/// Where a `collect` Job mounts the run's volume.
pub const VOLUME_MOUNT: &str = "/volume";
/// Where a step whose standard output goes to a file writes it; the step's own directory on the
/// volume (`.qed/steps/<n>`), and nothing else of the volume it does not mount.
pub const STEP_OUT: &str = "/qed-step";
/// Where a batch pod mounts its own directory on the volume ([`batch_dir`]): the plan, the report
/// with the members' logs, and each member's standard output (ADR 0046, decision 3).
pub const BATCH_DIR: &str = "/qed-batch";
/// How much longer a batch pod may live than its supervisor: its container's start and the report.
const BATCH_POD_MARGIN: Duration = Duration::from_secs(300);

pub(super) const MIN_POD_DEADLINE: Duration = Duration::from_secs(60);
/// How much longer a Job may live than its pod: the time to find a node and pull the image.
pub(super) const JOB_STARTUP_MARGIN: Duration = Duration::from_secs(600);
/// What a `collect` Job's container requests, and limits for memory.
const COLLECT_CPU: &str = "250m";
const COLLECT_MEMORY: &str = "512Mi";

/// What one run holds at most against each quota resource. Its steps share a memory budget,
/// and each step holds at most one pod (its collect or step Job) at a time.
pub fn run_need(s: &JobSettings) -> anyhow::Result<BTreeMap<String, i64>> {
    let amount = |key: &str, value: &str| {
        super::cluster::amount(key, value)
            .ok_or_else(|| anyhow::anyhow!("{value:?} is not an amount of {key}"))
    };
    let memory = i64::try_from(memory_bytes(&s.run_memory)?)?;
    anyhow::ensure!(
        memory >= amount("memory", COLLECT_MEMORY)?,
        "QED_RUN_MEMORY must cover a collect Job's memory ({COLLECT_MEMORY})"
    );
    let pods = i64::try_from(s.run_steps)?;
    let cpu = amount("cpu", &s.step_cpu)?
        .max(amount("cpu", COLLECT_CPU)?)
        .checked_mul(pods)
        .ok_or_else(|| anyhow::anyhow!("QED_RUN_STEPS times QED_STEP_CPU is out of range"))?;
    Ok(BTreeMap::from([
        ("persistentvolumeclaims".into(), 1),
        ("count/persistentvolumeclaims".into(), 1),
        ("pods".into(), pods),
        ("count/pods".into(), pods),
        ("requests.memory".into(), memory),
        ("memory".into(), memory),
        ("limits.memory".into(), memory),
        ("requests.cpu".into(), cpu),
        ("cpu".into(), cpu),
    ]))
}

pub(super) fn job_deadline(pod_deadline: Duration) -> Duration {
    pod_deadline.max(MIN_POD_DEADLINE) + JOB_STARTUP_MARGIN
}

#[derive(Debug, Clone)]
pub struct JobSettings {
    pub namespace: String,
    /// The verifier image by digest, as the admission policy's parameter names it.
    pub image: String,
    pub environment_images: BTreeMap<String, String>,
    pub runtime_class: String,
    /// Label and value of the QED Lean pool: its node selector and its taint.
    pub pool: (String, String),
    pub priority_class: Option<String>,
    /// The worker's work root: a run's directory is `<work_root>/qed-run-<id>`, and its volume
    /// holds what is under it at the same relative paths.
    pub work_root: PathBuf,
    pub volume_size: String,
    pub storage_class: Option<String>,
    /// What a step requests and may use, unless QED measured less for it (`Command::memory`).
    pub step_memory: String,
    /// The least a step with a measured need requests (`QED_STEP_MEMORY_MIN`). Set it to
    /// `step_memory` to give every step the same.
    pub step_memory_min: String,
    pub step_cpu: String,
    /// Steps of one run at once (`QED_RUN_STEPS`). One by default: a run takes one step pod at a
    /// time, as before ADR 0024.
    pub run_steps: usize,
    /// What the steps of one run request together at most (`QED_RUN_MEMORY`); `step_memory` by
    /// default. Steps of a run share its ReadWriteOnce volume, so they must fit one node together.
    pub run_memory: String,
    /// Finished Jobs go away after this even when the worker is gone.
    pub ttl_after_finished: Duration,
    pub collect_timeout: Duration,
    /// The most a step's outputs may weigh, packed.
    pub max_output_bytes: u64,
    pub chunk_bytes: u64,
    /// Staging wire encoding, raw unless explicitly enabled by the worker operator.
    pub stage_codec: qed_verify::wire::Codec,
    /// Whether trusted exact-pair gzip selection is permitted with a raw global codec.
    pub stage_codec_canary: bool,
    /// Environment ID and exact image pin for the trusted first-placement canary.
    pub warm_library: Option<(String, String)>,
    /// The Secret the kubelet pulls the private verifier image with (`QED_VERIFY_PULL_SECRET`,
    /// ADR 0007). Pods name it in `imagePullSecrets` only, so no container can read it.
    pub pull_secret: Option<String>,
    /// A member command's limit in a batch pod (`QED_PAIR_GROUP_STEP_SECS`, ADR 0046).
    pub batch_step: Duration,
}

impl JobSettings {
    pub(super) fn collect_url_ttl(&self) -> Duration {
        // Sign before submitting the Job. Allow a minute to prepare and submit the plan.
        job_deadline(self.collect_timeout) + Duration::from_secs(60)
    }

    /// The memory a step requests and may use, in whole MiB expressed in bytes: its measured
    /// need bounded by the configured minimum and the most it may use ([`Self::most_memory_of`]),
    /// rounded up to a whole MiB.
    pub fn step_memory_of(&self, cmd: &Command) -> anyhow::Result<u64> {
        whole_mib(match cmd.memory {
            Some(need) => need
                .max(bytes(&self.step_memory_min)?)
                .min(self.most_memory_of(cmd)?),
            None => bytes(&self.step_memory)?,
        })
    }

    /// The most memory a step may use, after it used all it asked for: the step memory, or, for a
    /// step whose command names its own (`Command::retry_memory`, a library replay root's attempt),
    /// that much, at least `QED_STEP_MEMORY_MIN` and never more than the run's memory, which all
    /// steps of the run share on one node. Such a step that asks for less than the step memory does not
    /// run again with the step memory: its attempt's memory is all it has (ADR 0048, decision 2).
    pub fn most_memory_of(&self, cmd: &Command) -> anyhow::Result<u64> {
        whole_mib(match cmd.retry_memory {
            Some(own) => own
                .max(bytes(&self.step_memory_min)?)
                .min(bytes(&self.run_memory)?),
            None => bytes(&self.step_memory)?,
        })
    }

    /// A step's copy Jobs run in turn with it and can need more memory than a small step.
    pub(super) fn step_reservation_of(&self, cmd: &Command) -> anyhow::Result<u64> {
        reservation(self.step_memory_of(cmd)?)
    }
}

/// What a pod of `memory` bytes holds of its run's memory: its copy Jobs run in turn with it and
/// can need more than it.
pub(super) fn reservation(memory: u64) -> anyhow::Result<u64> {
    Ok(memory.max(bytes(COLLECT_MEMORY)?))
}

/// A quantity rounded up to the unit used by pod requests and the run's memory semaphore.
pub(crate) fn memory_bytes(quantity: &str) -> anyhow::Result<u64> {
    whole_mib(bytes(quantity)?)
}

fn whole_mib(bytes: u64) -> anyhow::Result<u64> {
    bytes
        .div_ceil(1 << 20)
        .checked_mul(1 << 20)
        .ok_or_else(|| anyhow::anyhow!("memory rounded to MiB is out of range"))
}

/// A Kubernetes memory quantity in bytes: a whole number with an optional suffix `Ki`, `Mi`, `Gi`,
/// `Ti`, `k`, `M`, `G` or `T`.
pub fn bytes(quantity: &str) -> anyhow::Result<u64> {
    let digits = quantity.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit: u64 = match &quantity[digits.len()..] {
        "" => 1,
        "k" => 1_000,
        "M" => 1_000_000,
        "G" => 1_000_000_000,
        "T" => 1_000_000_000_000,
        "Ki" => 1 << 10,
        "Mi" => 1 << 20,
        "Gi" => 1 << 30,
        "Ti" => 1 << 40,
        other => anyhow::bail!("unknown unit {other:?}; use Mi or Gi"),
    };
    let n: u64 = digits
        .parse()
        .map_err(|_| anyhow::anyhow!("not a whole number of bytes, Mi or Gi"))?;
    n.checked_mul(unit)
        .filter(|&b| b > 0)
        .ok_or_else(|| anyhow::anyhow!("out of range"))
}

/// Whether the API server accepts `name` as a Secret's name: a DNS-1123 subdomain
/// (`IsDNS1123Subdomain` in k8s.io/apimachinery), at most 253 characters of `a-z`, `0-9`, `-` and
/// `.`, each part between dots starting and ending with a letter or digit.
pub fn is_secret_name(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').all(|part| {
            !part.is_empty()
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        })
}

fn labels(run: &str, step: &str) -> Value {
    json!({
        "app.kubernetes.io/name": "qed-verify-step",
        "app.kubernetes.io/part-of": "qed",
        "qed.so/run": run,
        "qed.so/step": step,
    })
}

/// The `qed.so/step` label of a step: `fetch` for a step with network (the only label the network
/// policies let out), `build` for a build, `replay` for the rest.
pub fn step_label(cmd: &Command) -> &'static str {
    match (cmd.network, cmd.stage) {
        (true, _) => "fetch",
        (false, Stage::Build) => "build",
        (false, _) => "replay",
    }
}

/// The run's volume.
pub fn volume(s: &JobSettings, name: &str, run: &str) -> anyhow::Result<PersistentVolumeClaim> {
    let mut v = json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": {"name": name, "namespace": s.namespace, "labels": {
            "app.kubernetes.io/name": "qed-verify-run", "app.kubernetes.io/part-of": "qed", "qed.so/run": run}},
        "spec": {"accessModes": ["ReadWriteOnce"], "resources": {"requests": {"storage": s.volume_size}}},
    });
    if let Some(c) = &s.storage_class {
        v["spec"]["storageClassName"] = json!(c);
    }
    Ok(serde_json::from_value(v)?)
}

fn pod_spec(
    s: &JobSettings,
    deadline: Duration,
    container: Value,
    claim: &str,
    tmp: &str,
) -> Value {
    let (key, value) = &s.pool;
    let mut spec = json!({
        "restartPolicy": "Never",
        "runtimeClassName": s.runtime_class,
        "automountServiceAccountToken": false,
        "enableServiceLinks": false,
        "nodeSelector": {key: value},
        "tolerations": [{"key": key, "operator": "Equal", "value": value, "effect": "NoSchedule"}],
        "activeDeadlineSeconds": deadline.max(MIN_POD_DEADLINE).as_secs(),
        "terminationGracePeriodSeconds": 5,
        "securityContext": {"runAsUser": 65534, "runAsGroup": 65534, "runAsNonRoot": true,
            "fsGroup": 65534, "fsGroupChangePolicy": "OnRootMismatch",
            "seccompProfile": {"type": "RuntimeDefault"}},
        "containers": [container],
        "volumes": [
            {"name": "run", "persistentVolumeClaim": {"claimName": claim}},
            {"name": "tmp", "emptyDir": {"sizeLimit": tmp}},
        ],
    });
    if let Some(p) = &s.priority_class {
        spec["priorityClassName"] = json!(p);
    }
    if let Some(name) = &s.pull_secret {
        spec["imagePullSecrets"] = json!([{"name": name}]);
    }
    spec
}

fn container_security() -> Value {
    json!({"allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "privileged": false,
        "runAsNonRoot": true, "capabilities": {"drop": ["ALL"]}, "seccompProfile": {"type": "RuntimeDefault"}})
}

fn job(
    s: &JobSettings,
    name: &str,
    run: &str,
    step: &str,
    deadline: Duration,
    pod: Value,
) -> anyhow::Result<Job> {
    let l = labels(run, step);
    Ok(serde_json::from_value(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {"name": name, "namespace": s.namespace, "labels": l},
        "spec": {
            "backoffLimit": 0,
            // The pod's own deadline starts when it is placed; this one also covers the wait for
            // a node and the image.
            "activeDeadlineSeconds": job_deadline(deadline).as_secs(),
            "ttlSecondsAfterFinished": s.ttl_after_finished.as_secs(),
            "template": {"metadata": {"labels": l}, "spec": pod},
        },
    }))?)
}

/// Prefer the node the run's volume is attached to. A Hetzner volume attaches to one node at a
/// time: a pod on another node waits for the volume to detach and attach again, about 30 seconds
/// each time. The affinity is a preference: when that node is full or gone, the pod runs elsewhere
/// and the volume follows it.
pub fn prefer_node(job: &mut Job, node: &str) {
    prefer_nodes(job, &[node.into()]);
}

/// Only a scheduling preference. Empty candidates leave all existing constraints alone.
pub fn prefer_nodes(job: &mut Job, nodes: &[String]) {
    if nodes.is_empty() {
        return;
    }
    let Some(pod) = job.spec.as_mut().and_then(|s| s.template.spec.as_mut()) else {
        return;
    };
    pod.affinity
        .get_or_insert_with(Affinity::default)
        .node_affinity
        .get_or_insert_with(NodeAffinity::default)
        .preferred_during_scheduling_ignored_during_execution
        .get_or_insert_with(Vec::new)
        // A node field selector accepts exactly one value for In. Each node gets
        // its own equal-weight preference, leaving every existing term intact.
        .extend(nodes.iter().map(|node| PreferredSchedulingTerm {
            weight: 100,
            preference: NodeSelectorTerm {
                match_fields: Some(vec![NodeSelectorRequirement {
                    key: "metadata.name".into(),
                    operator: "In".into(),
                    values: Some(vec![node.clone()]),
                }]),
                ..Default::default()
            },
        }));
}

/// Require the node of the run's live pods, where its volume is attached: a pod of the run on
/// another node would wait until every pod of the run there has ended (ADR 0024). A pod that cannot
/// get room there waits for it, within its Job's deadline.
pub fn require_node(job: &mut Job, node: &str) {
    let Some(pod) = job.spec.as_mut().and_then(|s| s.template.spec.as_mut()) else {
        return;
    };
    pod.affinity = Some(Affinity {
        node_affinity: Some(NodeAffinity {
            required_during_scheduling_ignored_during_execution: Some(NodeSelector {
                node_selector_terms: vec![NodeSelectorTerm {
                    match_fields: Some(vec![NodeSelectorRequirement {
                        key: "metadata.name".into(),
                        operator: "In".into(),
                        values: Some(vec![node.into()]),
                    }]),
                    ..Default::default()
                }],
            }),
            ..Default::default()
        }),
        ..Default::default()
    });
}

/// A mount of the run's volume in a step: its path in the container, the path on the volume
/// (empty for the whole volume), and whether the step may write there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub path: PathBuf,
    pub sub: String,
    pub writable: bool,
}

/// The run directory of a command: `<work_root>/<first component>` of its working directory or of
/// the first path it mounts under the work root.
pub fn run_dir(work_root: &Path, cmd: &Command) -> Option<PathBuf> {
    std::iter::once(&cmd.cwd)
        .chain(cmd.rw.iter())
        .chain(cmd.ro.iter())
        .chain(cmd.stdout_to.iter())
        .find_map(|p| {
            let first = p.strip_prefix(work_root).ok()?.components().next()?;
            Some(work_root.join(first))
        })
}

/// The step's mounts of the run's volume, parents first; a path both read and written is written.
/// Paths outside the run's directory are the image's own (toolchains, environments).
pub fn mounts(dir: &Path, cmd: &Command) -> anyhow::Result<Vec<Mount>> {
    crate::private_dependencies::validate_mounts(dir, cmd)?;
    let mut out: Vec<Mount> = Vec::new();
    for (p, writable) in cmd
        .rw
        .iter()
        .map(|p| (p, true))
        .chain(cmd.ro.iter().map(|p| (p, false)))
    {
        if out.iter().any(|m| &m.path == p) {
            continue;
        }
        let sub = if p == dir {
            String::new()
        } else if p.starts_with(dir) {
            rel_under(dir, p).ok_or_else(|| {
                anyhow::anyhow!("{} is not a plain path under the run", p.display())
            })?
        } else {
            continue;
        };
        out.push(Mount {
            path: p.clone(),
            sub,
            writable,
        });
    }
    out.sort_by_key(|m| m.path.components().count());
    if cmd.cwd.starts_with(dir) && !out.iter().any(|m| cmd.cwd.starts_with(&m.path)) {
        anyhow::bail!(
            "the step's working directory {} is not one of its mounts",
            cmd.cwd.display()
        );
    }
    Ok(out)
}

/// The one environment image a step reads, if any. Paths come from the
/// loaded profile. Reject an unknown or writable library path rather than
/// silently running without the pinned dependency environment.
pub(super) fn step_environment<'a>(
    s: &'a JobSettings,
    cmd: &Command,
) -> anyhow::Result<Option<(&'a str, &'a str)>> {
    let prefix = Path::new("/opt/env");
    anyhow::ensure!(
        !cmd.rw.iter().any(|p| p.starts_with(prefix)),
        "a step cannot write the qualified environment"
    );
    let mut selected: Option<(&str, &str)> = None;
    for p in cmd.ro.iter().filter(|p| p.starts_with(prefix)) {
        anyhow::ensure!(
            !p.components().any(|c| c == std::path::Component::ParentDir),
            "environment path must not traverse directories"
        );
        let (id, image) = s
            .environment_images
            .iter()
            .find(|(id, _)| p.starts_with(crate::config::environment_root(id)))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "step names an unconfigured environment path {}",
                    p.display()
                )
            })?;
        anyhow::ensure!(
            selected.is_none_or(|(other, _)| other == id.as_str()),
            "step names more than one environment"
        );
        selected = Some((id.as_str(), image.as_str()));
    }
    Ok(selected)
}

/// The Job of one step.
pub fn step_job(
    s: &JobSettings,
    name: &str,
    run: &str,
    claim: &str,
    dir: &Path,
    seq: u32,
    cmd: &Command,
) -> anyhow::Result<Job> {
    let mut volume_mounts: Vec<Value> = mounts(dir, cmd)?
        .iter()
        .map(|m| {
            let mut v = json!({"name": "run", "mountPath": m.path.display().to_string(), "readOnly": !m.writable});
            if !m.sub.is_empty() {
                v["subPath"] = json!(m.sub);
            }
            v
        })
        .collect();
    volume_mounts.push(json!({"name": "tmp", "mountPath": "/tmp"}));
    let library = step_environment(s, cmd)?;
    if let Some((id, _)) = library {
        volume_mounts.push(json!({
            "name": "environment", "mountPath": crate::config::environment_root(id),
            "subPath": format!("opt/env/{id}"), "readOnly": true
        }));
    }
    // A step's temporary directories are empty directories of the pod's own, never copied back.
    let mut volumes = Vec::new();
    for (i, p) in cmd.scratch.iter().enumerate() {
        let name = format!("scratch-{i}");
        volume_mounts
            .push(json!({"name": name, "mountPath": p.display().to_string(), "readOnly": false}));
        volumes.push(json!({"name": name, "emptyDir": {"sizeLimit": "1Gi"}}));
    }
    let mut argv = cmd.argv.clone();
    if cmd.stdout_to.is_some() {
        volume_mounts.push(json!({"name": "run", "mountPath": STEP_OUT, "subPath": step_dir(seq), "readOnly": false}));
        let mut wrapped = vec![
            "/bin/sh".to_string(),
            "-c".into(),
            format!("exec \"$@\" > {STEP_OUT}/stdout"),
            "step".into(),
        ];
        wrapped.extend(argv);
        argv = wrapped;
    }
    let mut env: Vec<Value> = cmd
        .env
        .iter()
        .map(|(k, v)| json!({"name": k, "value": v}))
        .collect();
    if !cmd.env.iter().any(|(k, _)| k == "HOME") {
        env.push(json!({"name": "HOME", "value": "/tmp"}));
    }
    let memory = format!("{}Mi", s.step_memory_of(cmd)? / (1 << 20));
    let mut container = json!({
        "name": "step",
        "image": s.image,
        "imagePullPolicy": "IfNotPresent",
        "command": argv,
        "workingDir": cmd.cwd.display().to_string(),
        "env": env,
        "resources": {"requests": {"cpu": s.step_cpu, "memory": memory, "ephemeral-storage": "1Gi"},
                      "limits": {"memory": memory, "ephemeral-storage": "8Gi"}},
        "securityContext": container_security(),
        "volumeMounts": volume_mounts,
    });
    // The qed-verify LimitRange already applies this CPU limit to every step
    // without one. Declare it in the exact pilot Job to prevent the Pod-only
    // LimitRanger mutation and annotation from invalidating strict readback.
    // Ordinary Jobs retain their existing defaults.
    if cmd.strict_dependency_readback {
        container["resources"]["limits"]["cpu"] = json!("2");
    }
    if let Some((_, image)) = library {
        volumes.push(json!({
            "name": "environment", "image": {"reference": image, "pullPolicy": "IfNotPresent"}
        }));
    }
    let mut pod = pod_spec(s, cmd.timeout, container, claim, "4Gi");
    if let Some(all) = pod["volumes"].as_array_mut() {
        all.extend(volumes);
    }
    let mut job = job(s, name, run, step_label(cmd), cmd.timeout, pod)?;
    if cmd.strict_dependency_readback {
        anyhow::ensure!(
            !cmd.network
                && s.namespace == "qed-verify"
                && s.runtime_class == "gvisor-qed"
                && s.priority_class.as_deref() == Some("qed-verify")
                && qed_verify::telemetry::StrictDependencyReadback::pinned_digest(&s.image)
                    .is_some(),
            "strict dependency readback requires the pinned offline QED sandbox"
        );
        let label = super::strict_dependency::LABEL;
        job.metadata
            .labels
            .get_or_insert_with(BTreeMap::new)
            .insert(label.into(), "required".into());
        job.spec
            .as_mut()
            .and_then(|s| s.template.metadata.as_mut())
            .context("strict Job template missing")?
            .labels
            .get_or_insert_with(BTreeMap::new)
            .insert(label.into(), "required".into());
    }
    Ok(job)
}

/// The step's own directory on the volume.
pub fn step_dir(seq: u32) -> String {
    format!(".qed/steps/{seq}")
}

/// A batch's own directory on the volume, mounted at [`BATCH_DIR`] in its pod.
pub fn batch_dir(seq: u32) -> String {
    format!(".qed/batches/{seq}")
}

/// A member of a batch pod: its command as the plan names it, and its mounts of the run's volume.
pub struct BatchMember {
    pub cmd: Command,
    pub mounts: Vec<Mount>,
}

/// What a batch pod may take: `seconds` for its supervisor, and the margin for its start.
pub(super) fn batch_pod_deadline(seconds: u64) -> Duration {
    Duration::from_secs(seconds) + BATCH_POD_MARGIN
}

/// The Job of one batch of a pair group (ADR 0046, decision 3): `qed-verify batch` with the plan
/// of SHA-256 `plan_sha256` in [`BATCH_DIR`], allowed `seconds`. The pod is made as a step's pod is
/// and requests `memory`, enough for its largest member, since the members run one after another.
/// It mounts every member's paths where a step pod of the member's own would, each member's
/// scratch directories as empty directories of their own, the environment image the members share,
/// and the batch's own directory.
#[allow(clippy::too_many_arguments)]
pub fn batch_job(
    s: &JobSettings,
    name: &str,
    run: &str,
    claim: &str,
    seq: u32,
    members: &[BatchMember],
    plan_sha256: &str,
    seconds: u64,
    memory: u64,
) -> anyhow::Result<Job> {
    let first = members
        .first()
        .ok_or_else(|| anyhow::anyhow!("a batch has no member"))?;
    let label = step_label(&first.cmd);
    anyhow::ensure!(
        !first.cmd.network,
        "a batch pod has no network; a step with one runs alone"
    );
    let library = step_environment(s, &first.cmd)?;
    let mut mounts: Vec<&Mount> = Vec::new();
    for m in members {
        anyhow::ensure!(
            step_label(&m.cmd) == label,
            "the members of a batch share one network and admission class"
        );
        anyhow::ensure!(
            step_environment(s, &m.cmd)? == library,
            "the members of a batch read one environment"
        );
        mounts.extend(&m.mounts);
    }
    // Parents first, as for a step.
    mounts.sort_by_key(|m| m.path.components().count());
    let mut volume_mounts: Vec<Value> = mounts
        .iter()
        .map(|m| json!({"name": "run", "mountPath": m.path.display().to_string(), "subPath": m.sub, "readOnly": !m.writable}))
        .collect();
    volume_mounts.push(json!({"name": "run", "mountPath": BATCH_DIR, "subPath": batch_dir(seq), "readOnly": false}));
    volume_mounts.push(json!({"name": "tmp", "mountPath": "/tmp"}));
    if let Some((id, _)) = library {
        volume_mounts.push(json!({
            "name": "environment", "mountPath": crate::config::environment_root(id),
            "subPath": format!("opt/env/{id}"), "readOnly": true
        }));
    }
    let mut volumes = Vec::new();
    // The pod keeps each member's scratch directories until it ends, so its ephemeral storage
    // grows by their limit, 1Gi each, beyond what one step may use.
    let mut storage_gib = 8;
    for (k, m) in members.iter().enumerate() {
        for (i, p) in m.cmd.scratch.iter().enumerate() {
            storage_gib += 1;
            let name = format!("scratch-{k}-{i}");
            volume_mounts.push(
                json!({"name": name, "mountPath": p.display().to_string(), "readOnly": false}),
            );
            volumes.push(json!({"name": name, "emptyDir": {"sizeLimit": "1Gi"}}));
        }
    }
    if let Some((_, image)) = library {
        volumes.push(json!({
            "name": "environment", "image": {"reference": image, "pullPolicy": "IfNotPresent"}
        }));
    }
    let memory = format!("{}Mi", memory.div_ceil(1 << 20));
    let container = json!({
        "name": "batch",
        "image": s.image,
        "imagePullPolicy": "IfNotPresent",
        "command": [VERIFY_BIN, "batch", "--plan", format!("{BATCH_DIR}/plan.json"),
            "--plan-sha256", plan_sha256, "--report", format!("{BATCH_DIR}/report"),
            "--seconds", seconds.to_string()],
        "workingDir": "/tmp",
        "env": [{"name": "HOME", "value": "/tmp"}],
        "resources": {"requests": {"cpu": s.step_cpu, "memory": memory, "ephemeral-storage": "1Gi"},
                      "limits": {"memory": memory, "ephemeral-storage": format!("{storage_gib}Gi")}},
        "securityContext": container_security(),
        "volumeMounts": volume_mounts,
    });
    let deadline = batch_pod_deadline(seconds);
    let mut pod = pod_spec(s, deadline, container, claim, "4Gi");
    if let Some(all) = pod["volumes"].as_array_mut() {
        all.extend(volumes);
    }
    job(s, name, run, label, deadline, pod)
}

/// A `collect` Job: `qed-verify collect` with the plan at `plan_url`, the whole volume mounted.
pub fn collect_job(
    s: &JobSettings,
    name: &str,
    run: &str,
    claim: &str,
    plan_url: &str,
    plan_sha256: &str,
) -> anyhow::Result<Job> {
    let scratch = format!("{}Mi", (s.max_output_bytes >> 20) + 512);
    let container = json!({
        "name": "collect",
        "image": s.image,
        "imagePullPolicy": "IfNotPresent",
        "command": [VERIFY_BIN, "collect", "--plan", plan_url, "--plan-sha256", plan_sha256,
            "--root", VOLUME_MOUNT, "--scratch", "/tmp"],
        "workingDir": "/tmp",
        "env": [{"name": "HOME", "value": "/tmp"}],
        "resources": {"requests": {"cpu": COLLECT_CPU, "memory": COLLECT_MEMORY, "ephemeral-storage": "1Gi"},
                      "limits": {"memory": COLLECT_MEMORY, "ephemeral-storage": scratch}},
        "securityContext": container_security(),
        "volumeMounts": [
            {"name": "run", "mountPath": VOLUME_MOUNT, "readOnly": false},
            {"name": "tmp", "mountPath": "/tmp"},
        ],
    });
    let pod = pod_spec(s, s.collect_timeout, container, claim, &scratch);
    job(s, name, run, "collect", s.collect_timeout, pod)
}

/// Settings as stubbi/cloud would give them, for tests.
#[cfg(test)]
pub(crate) fn test_settings(work_root: &Path) -> JobSettings {
    JobSettings {
        namespace: "qed-verify".into(),
        image: "ghcr.io/stubbi/qed-verify@sha256:00".into(),
        environment_images: BTreeMap::new(),
        runtime_class: "gvisor-qed".into(),
        pool: ("sciencehub.sh/pool".into(), "qed-lean".into()),
        priority_class: Some(crate::kube::DEFAULT_PRIORITY_CLASS.into()),
        work_root: work_root.to_path_buf(),
        volume_size: "20Gi".into(),
        storage_class: None,
        step_memory: "14Gi".into(),
        step_memory_min: "1Gi".into(),
        step_cpu: "1".into(),
        run_steps: 1,
        run_memory: "14Gi".into(),
        ttl_after_finished: Duration::from_secs(600),
        collect_timeout: Duration::from_secs(900),
        max_output_bytes: 4 << 30,
        chunk_bytes: 64 << 20,
        stage_codec: qed_verify::wire::Codec::Raw,
        stage_codec_canary: false,
        warm_library: None,
        pull_secret: None,
        batch_step: Duration::from_secs(600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> JobSettings {
        test_settings(Path::new("/var/lib/qed/work"))
    }

    #[test]
    fn capacity_counts_the_whole_parallel_run() {
        let mut settings = settings();
        settings.step_memory = "10Gi".into();
        settings.run_memory = "20Gi".into();
        settings.run_steps = 6;
        settings.step_cpu = "1".into();
        let need = run_need(&settings).unwrap();
        assert_eq!(need["pods"], 6);
        assert_eq!(need["count/pods"], 6);
        assert_eq!(need["requests.memory"], 20 << 30);
        assert_eq!(need["limits.memory"], 20 << 30);
        assert_eq!(need["requests.cpu"], 6000);
        assert_eq!(need["persistentvolumeclaims"], 1);
        settings.step_cpu = "100m".into();
        assert_eq!(run_need(&settings).unwrap()["requests.cpu"], 1500);
    }

    #[test]
    fn admission_reserves_the_actual_rounded_pod_memory() {
        let mut s = settings();
        s.step_memory = "10G".into();
        s.run_memory = s.step_memory.clone();
        let dir = s.work_root.join("qed-run-1");
        let cmd = build_cmd(&dir);
        let job =
            serde_json::to_value(step_job(&s, "n", "1", "c", &dir, 1, &cmd).unwrap()).unwrap();
        let memory =
            job["spec"]["template"]["spec"]["containers"][0]["resources"]["requests"]["memory"]
                .as_str()
                .unwrap();
        let reserved = bytes(memory).unwrap();
        assert_eq!(reserved, 9537 << 20);
        assert_eq!(s.step_memory_of(&cmd).unwrap(), reserved);
        assert_eq!(run_need(&s).unwrap()["requests.memory"], reserved as i64);
        assert_eq!(s.step_reservation_of(&cmd).unwrap(), reserved);
    }

    #[test]
    fn soft_node_hint_keeps_existing_constraints() {
        let s = settings();
        let mut job = collect_job(
            &s,
            "qed-x-in",
            "x",
            "qed-run-x",
            "https://example.test",
            "sha",
        )
        .unwrap();
        require_node(&mut job, "volume-node");
        prefer_node(&mut job, "existing-node");
        let before = serde_json::to_value(&job).unwrap();
        let base = &before["spec"]["template"]["spec"];
        prefer_nodes(&mut job, &[]);
        assert_eq!(serde_json::to_value(&job).unwrap(), before);
        prefer_nodes(&mut job, &["warm-a".into(), "warm-b".into()]);
        let after = serde_json::to_value(&job).unwrap();
        let pod = &after["spec"]["template"]["spec"];
        assert_eq!(pod["nodeSelector"], base["nodeSelector"]);
        let affinity = "requiredDuringSchedulingIgnoredDuringExecution";
        assert_eq!(
            pod["affinity"]["nodeAffinity"][affinity],
            base["affinity"]["nodeAffinity"][affinity],
        );
        let preference = "preferredDuringSchedulingIgnoredDuringExecution";
        let terms = pod["affinity"]["nodeAffinity"][preference]
            .as_array()
            .unwrap();
        assert_eq!(terms.len(), 3);
        assert_eq!(terms[0], base["affinity"]["nodeAffinity"][preference][0]);
        for (term, node) in terms[1..].iter().zip(["warm-a", "warm-b"]) {
            assert_eq!(term["weight"], 100);
            assert_eq!(
                term["preference"]["matchFields"],
                serde_json::json!([
                    {"key": "metadata.name", "operator": "In", "values": [node]}
                ])
            );
        }
    }

    #[test]
    fn collect_urls_cover_the_job_deadline_with_one_minute_to_submit() {
        let mut s = settings();
        for (timeout, expected) in [(30, 660), (900, 1500), (1800, 2400)] {
            s.collect_timeout = Duration::from_secs(timeout);
            let job = collect_job(
                &s,
                "qed-x-in",
                "x",
                "qed-run-x",
                "https://example.test",
                "sha",
            )
            .unwrap();
            let deadline = job.spec.unwrap().active_deadline_seconds.unwrap();
            assert_eq!(deadline, expected);
            assert_eq!(
                s.collect_url_ttl(),
                Duration::from_secs((deadline + 60) as u64)
            );
        }
    }

    fn build_cmd(dir: &Path) -> Command {
        Command {
            argv: vec![
                "/opt/lean/bin/lean".into(),
                "-o".into(),
                dir.join("build/solution/out.olean").display().to_string(),
            ],
            env: vec![(
                "LEAN_PATH".into(),
                dir.join("sealed/challenge").display().to_string(),
            )],
            cwd: dir.join("build/solution"),
            ro: vec![
                dir.join("sealed/challenge"),
                PathBuf::from("/opt/lean"),
                dir.join("in/solution"),
            ],
            rw: vec![dir.join("build/solution")],
            stdout_to: None,
            network: false,
            timeout: Duration::from_secs(1800),
            max_file_bytes: 0,
            stage: Stage::Build,
            ..Default::default()
        }
    }

    #[test]
    fn strict_dependency_main_jobs_are_explicitly_selected_and_offline() {
        let mut s = settings();
        s.image = format!("ghcr.io/stubbi/qed-verify@sha256:{}", "a".repeat(64));
        let dir = s.work_root.join("qed-run-1");
        let mut cmd = build_cmd(&dir);
        let ordinary = step_job(&s, "qed-x-001-step", "1", "qed-run-1", &dir, 1, &cmd).unwrap();
        let ordinary = serde_json::to_value(ordinary).unwrap();
        assert!(
            ordinary["metadata"]["labels"]
                .get("qed.so/strict-dependency-readback")
                .is_none()
        );
        assert!(
            ordinary["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]
                .get("cpu")
                .is_none()
        );
        cmd.strict_dependency_readback = true;
        let selected = step_job(&s, "qed-x-001-step", "1", "qed-run-1", &dir, 1, &cmd).unwrap();
        let selected = serde_json::to_value(selected).unwrap();
        assert_eq!(
            selected["metadata"]["labels"]["qed.so/strict-dependency-readback"],
            "required"
        );
        assert_eq!(
            selected["spec"]["template"]["metadata"]["labels"]["qed.so/strict-dependency-readback"],
            "required"
        );
        assert_eq!(
            selected["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]["cpu"],
            "2"
        );
        cmd.network = true;
        assert!(step_job(&s, "qed-x-001-step", "1", "qed-run-1", &dir, 1, &cmd).is_err());
    }

    #[test]
    fn a_step_job_is_locked_down_and_placed_on_the_qed_pool() {
        let s = settings();
        let dir = s.work_root.join("qed-run-1");
        let cmd = build_cmd(&dir);
        assert_eq!(run_dir(&s.work_root, &cmd), Some(dir.clone()));
        let j = serde_json::to_value(
            step_job(&s, "qed-x-001-step", "1", "qed-run-1", &dir, 1, &cmd).unwrap(),
        )
        .unwrap();
        assert_eq!(j["spec"]["backoffLimit"], 0);
        assert_eq!(j["spec"]["ttlSecondsAfterFinished"], 600);
        assert_eq!(j["spec"]["activeDeadlineSeconds"], 2400);
        let p = &j["spec"]["template"]["spec"];
        let c = &p["containers"][0];
        assert_eq!(p["runtimeClassName"], "gvisor-qed");
        // The default class, the one stubbi/cloud defines at -1. Below the autoscaler's expendable
        // cutoff no QED Lean node would ever start.
        assert_eq!(p["priorityClassName"], "qed-verify");
        assert_eq!(p["automountServiceAccountToken"], false);
        assert_eq!(p["nodeSelector"]["sciencehub.sh/pool"], "qed-lean");
        assert_eq!(
            p["tolerations"][0],
            json!({"key": "sciencehub.sh/pool", "operator": "Equal", "value": "qed-lean", "effect": "NoSchedule"})
        );
        assert_eq!(p["activeDeadlineSeconds"], 1800);
        assert_eq!(p["restartPolicy"], "Never");
        assert_eq!(p["securityContext"]["runAsUser"], 65534);
        assert_eq!(c["securityContext"]["readOnlyRootFilesystem"], true);
        assert_eq!(c["securityContext"]["capabilities"]["drop"][0], "ALL");
        assert_eq!(
            c["resources"]["requests"]["memory"],
            c["resources"]["limits"]["memory"]
        );
        assert_eq!(
            j["spec"]["template"]["metadata"]["labels"]["qed.so/step"],
            "build"
        );
        assert_eq!(
            j["spec"]["template"]["metadata"]["labels"]["qed.so/run"],
            "1"
        );
        assert!(c.get("envFrom").is_none());
        for v in p["volumes"].as_array().unwrap() {
            assert!(
                v.get("persistentVolumeClaim").is_some() || v.get("emptyDir").is_some(),
                "{v}"
            );
        }
        let mounts = c["volumeMounts"].as_array().unwrap();
        let find = |p: &str| mounts.iter().find(|m| m["mountPath"] == p).cloned();
        assert_eq!(
            find(&dir.join("sealed/challenge").display().to_string()).unwrap()["readOnly"],
            true
        );
        assert_eq!(
            find(&dir.join("build/solution").display().to_string()).unwrap()["subPath"],
            "build/solution"
        );
        assert_eq!(
            find(&dir.join("build/solution").display().to_string()).unwrap()["readOnly"],
            false
        );
        assert!(
            find("/opt/lean").is_none(),
            "the image's own paths are not mounted"
        );
        assert!(find(STEP_OUT).is_none());
    }

    #[test]
    fn a_step_mounts_only_its_pinned_environment_read_only() {
        let mut s = settings();
        let id = "v4.33.1-fc-9097e2f9";
        let pin = format!("ghcr.io/stubbi/qed-env@sha256:{}", "a".repeat(64));
        s.environment_images.insert(id.into(), pin.clone());
        s.environment_images.insert(
            "other".into(),
            format!("ghcr.io/stubbi/qed-env@sha256:{}", "b".repeat(64)),
        );
        let dir = s.work_root.join("qed-run-1");
        let mut cmd = build_cmd(&dir);
        let env = crate::config::environment_root(id);
        cmd.ro.push(env.join(".lake/build/lib/lean"));
        let j = serde_json::to_value(step_job(&s, "n", "1", "c", &dir, 1, &cmd).unwrap()).unwrap();
        let pod = &j["spec"]["template"]["spec"];
        assert_eq!(
            pod["volumes"].as_array().unwrap().last().unwrap()["image"]["reference"],
            pin
        );
        let m = pod["containers"][0]["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "environment")
            .unwrap();
        assert_eq!(m["mountPath"], env.to_str().unwrap());
        assert_eq!(m["subPath"], format!("opt/env/{id}"));
        assert_eq!(m["readOnly"], true);
        cmd.ro.push(PathBuf::from("/opt/env/other/lib"));
        assert!(step_job(&s, "n", "1", "c", &dir, 1, &cmd).is_err());
        cmd.ro.pop();
        cmd.rw.push(env.join("bad"));
        assert!(step_job(&s, "n", "1", "c", &dir, 1, &cmd).is_err());
        cmd.rw.pop();
        cmd.ro.push(PathBuf::from("/opt/env/not-admitted/lib"));
        assert!(step_job(&s, "n", "1", "c", &dir, 1, &cmd).is_err());
    }

    #[test]
    fn standard_output_goes_to_the_steps_own_directory() {
        let s = settings();
        let dir = s.work_root.join("qed-run-1");
        let cmd = Command {
            argv: vec!["qed-export".into(), "M".into()],
            cwd: PathBuf::from("/tmp"),
            ro: vec![dir.join("sealed/challenge")],
            stdout_to: Some(dir.join("exports/challenge.ndjson")),
            timeout: Duration::from_secs(10),
            ..Default::default()
        };
        let j = serde_json::to_value(step_job(&s, "n", "1", "c", &dir, 7, &cmd).unwrap()).unwrap();
        let c = &j["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(c["command"][0], "/bin/sh");
        assert_eq!(c["command"][2], "exec \"$@\" > /qed-step/stdout");
        let mounts = c["volumeMounts"].as_array().unwrap();
        assert!(mounts.iter().any(|m| m["mountPath"] == STEP_OUT
            && m["subPath"] == ".qed/steps/7"
            && m["readOnly"] == false));
        assert!(
            !mounts
                .iter()
                .any(|m| m["mountPath"].as_str().unwrap().ends_with("/exports")),
            "the exports are not writable"
        );
        assert_eq!(
            j["spec"]["template"]["metadata"]["labels"]["qed.so/step"],
            "replay"
        );
        let fetch = Command {
            network: true,
            ..cmd
        };
        let j =
            serde_json::to_value(step_job(&s, "n", "1", "c", &dir, 8, &fetch).unwrap()).unwrap();
        assert_eq!(
            j["spec"]["template"]["metadata"]["labels"]["qed.so/step"],
            "fetch"
        );
    }

    #[test]
    fn every_pod_names_the_pull_secret_when_one_is_set() {
        let mut s = settings();
        let dir = s.work_root.join("qed-run-1");
        let cmd = build_cmd(&dir);
        let pods = |s: &JobSettings| -> Vec<Value> {
            [
                step_job(s, "n", "1", "qed-run-1", &dir, 1, &cmd).unwrap(),
                collect_job(s, "n", "1", "qed-run-1", "https://h/p", &"a".repeat(64)).unwrap(),
            ]
            .iter()
            .map(|j| serde_json::to_value(j).unwrap()["spec"]["template"]["spec"].clone())
            .collect()
        };
        for p in pods(&s) {
            assert!(p.get("imagePullSecrets").is_none(), "{p}");
        }
        s.pull_secret = Some("ghcr-pull".into());
        for p in pods(&s) {
            assert_eq!(p["imagePullSecrets"], json!([{"name": "ghcr-pull"}]));
            assert!(
                p["volumes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|v| v.get("secret").is_none()),
                "{p}"
            );
        }
    }

    #[test]
    fn a_secret_name_is_what_the_api_server_accepts() {
        let longest = "a".repeat(253);
        for ok in [
            "ghcr-pull",
            "a",
            "0",
            "qed.verify-pull",
            "a-b.c-d",
            &longest,
        ] {
            assert!(is_secret_name(ok), "{ok}");
        }
        let too_long = "a".repeat(254);
        for bad in [
            "",
            "Ghcr-pull",
            "-a",
            "a-",
            ".a",
            "a.",
            "a..b",
            "a.-b",
            "a-.b",
            "a_b",
            "a b",
            " a",
            "a\n",
            "a/b",
            "ä",
            &too_long,
        ] {
            assert!(!is_secret_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn memory_quantities_are_read_as_kubernetes_writes_them() {
        assert_eq!(bytes("10Gi").unwrap(), 10 << 30);
        assert_eq!(bytes("512Mi").unwrap(), 512 << 20);
        assert_eq!(bytes("1G").unwrap(), 1_000_000_000);
        assert_eq!(bytes("4096").unwrap(), 4096);
        for bad in ["", "Gi", "0", "0Gi", "10GB", "-1Gi", "1.5Gi", "10 Gi"] {
            assert!(bytes(bad).is_err(), "{bad:?}");
        }
    }

    /// A step asks for what QED measured for it, at least `QED_STEP_MEMORY_MIN` and at most
    /// `QED_STEP_MEMORY`; a step QED measured nothing for asks for `QED_STEP_MEMORY`.
    #[test]
    fn a_step_asks_for_the_memory_measured_for_it_within_its_bounds() {
        let mut s = settings();
        let dir = s.work_root.join("qed-run-1");
        let mut cmd = build_cmd(&dir);
        let asked = |s: &JobSettings, cmd: &Command| {
            let j =
                serde_json::to_value(step_job(s, "n", "1", "c", &dir, 1, cmd).unwrap()).unwrap();
            let r = j["spec"]["template"]["spec"]["containers"][0]["resources"].clone();
            assert_eq!(r["requests"]["memory"], r["limits"]["memory"]);
            r["limits"]["memory"].as_str().unwrap().to_string()
        };
        assert_eq!(asked(&s, &cmd), "14336Mi");
        assert_eq!(s.step_reservation_of(&cmd).unwrap(), 14 << 30);
        // The advisory comparator read two 57,372,407-byte exports in the
        // hosted profile. Its memory hint rounds to 1,388 MiB, above collect.
        cmd.memory = Some(1_454_829_424);
        assert_eq!(asked(&s, &cmd), "1388Mi");
        assert_eq!(s.step_reservation_of(&cmd).unwrap(), 1388 << 20);
        for (need, asks) in [
            (3 << 30, "3072Mi"),
            (100 << 20, "1024Mi"),
            (50 << 30, "14336Mi"),
        ] {
            cmd.memory = Some(need);
            assert_eq!(asked(&s, &cmd), asks);
        }
        s.step_memory_min = s.step_memory.clone();
        cmd.memory = Some(3 << 30);
        assert_eq!(
            asked(&s, &cmd),
            "14336Mi",
            "the minimum at the default gives every step the same"
        );
        // A step that may run once more with more asks for the step memory first, and for more
        // only when the retry names it, up to the run's memory.
        s.step_memory = "10Gi".into();
        s.run_memory = "20Gi".into();
        cmd.memory = None;
        cmd.retry_memory = Some(16 << 30);
        assert_eq!(asked(&s, &cmd), "10240Mi");
        assert_eq!(s.most_memory_of(&cmd).unwrap(), 16 << 30);
        cmd.memory = Some(16 << 30);
        assert_eq!(asked(&s, &cmd), "16384Mi");
        assert_eq!(s.step_reservation_of(&cmd).unwrap(), 16 << 30);
        cmd.memory = Some(50 << 30);
        assert_eq!(asked(&s, &cmd), "16384Mi");
        s.run_memory = "12Gi".into();
        assert_eq!(asked(&s, &cmd), "12288Mi");
        cmd.retry_memory = None;
        assert_eq!(asked(&s, &cmd), "10240Mi");
        assert_eq!(s.most_memory_of(&cmd).unwrap(), 10 << 30);
    }

    /// The comparator's temporary files stay in the pod: an empty directory of its own, writable,
    /// and no part of the run's volume.
    #[test]
    fn a_scratch_directory_is_the_pods_own() {
        let s = settings();
        let dir = s.work_root.join("qed-run-1");
        let tmp = dir.join("comparator/tmp");
        let cmd = Command {
            cwd: dir.join("comparator"),
            ro: vec![dir.join("comparator"), dir.join("exports")],
            scratch: vec![tmp.clone()],
            timeout: Duration::from_secs(10),
            ..Default::default()
        };
        assert!(
            mounts(&dir, &cmd)
                .unwrap()
                .iter()
                .all(|m| m.path != tmp && !m.writable)
        );
        let j = serde_json::to_value(step_job(&s, "n", "1", "c", &dir, 1, &cmd).unwrap()).unwrap();
        let pod = &j["spec"]["template"]["spec"];
        let m = pod["containers"][0]["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["mountPath"] == tmp.to_str().unwrap())
            .unwrap()
            .clone();
        assert_eq!(m["readOnly"], false);
        assert!(m.get("subPath").is_none());
        let v = pod["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == m["name"])
            .unwrap();
        assert!(v.get("emptyDir").is_some(), "{v}");
    }

    #[test]
    fn a_working_directory_outside_the_mounts_is_refused() {
        let s = settings();
        let dir = s.work_root.join("qed-run-1");
        let cmd = Command {
            cwd: dir.join("nowhere"),
            ro: vec![dir.join("in")],
            ..Default::default()
        };
        assert!(mounts(&dir, &cmd).is_err());
    }

    #[test]
    fn a_collect_job_runs_only_the_verifier_on_the_whole_volume() {
        let s = settings();
        let j = serde_json::to_value(
            collect_job(
                &s,
                "n",
                "1",
                "qed-run-1",
                "https://h/plan?X-Amz-Signature=s",
                &"a".repeat(64),
            )
            .unwrap(),
        )
        .unwrap();
        let p = &j["spec"]["template"]["spec"];
        let c = &p["containers"][0];
        assert_eq!(c["command"][0], VERIFY_BIN);
        assert_eq!(c["command"][1], "collect");
        assert_eq!(c["image"], s.image);
        assert_eq!(
            j["spec"]["template"]["metadata"]["labels"]["qed.so/step"],
            "collect"
        );
        assert_eq!(p["automountServiceAccountToken"], false);
        assert_eq!(c["volumeMounts"][0]["mountPath"], VOLUME_MOUNT);
        assert!(c["volumeMounts"][0].get("subPath").is_none());
        let v = serde_json::to_value(volume(&s, "qed-run-1", "1").unwrap()).unwrap();
        assert_eq!(v["spec"]["resources"]["requests"]["storage"], "20Gi");
        assert_eq!(v["metadata"]["labels"]["qed.so/run"], "1");
    }
}
