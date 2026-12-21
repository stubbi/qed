//! The batch path's counted kernels: one-shot kernel pods (ADR 0056, decision 12, step 2). Each is
//! a bare pod used once, with no volume claim, so a check spends no Hetzner volume and none of the
//! volume API calls a run's volume costs.
//!
//! Each counted kernel of the environment runs its export input once ([`ExportInput`]) in a pod
//! of its own ([`kernel_pod`]) that has:
//!
//! - the request (`qed.kernel-request/v1`) on standard input, which the worker writes through the
//!   pod's attach stream ([`PodCluster::run`]) and the command reads from `/dev/stdin`; at most
//!   [`MAX_STDIN_BYTES`];
//! - the library image as an image volume at the environment's root, read only, which holds the
//!   library and its name table;
//! - `/tmp`, an `emptyDir` of [`TMP_LIMIT`], for what the command writes from the request;
//! - one CPU, its request and its limit, and a pod deadline of the kernel's limit exactly.
//!
//! One CPU means the kernel's CPU time never passes its wall time, and a kernel that a busy node
//! slowed ends early rather than late. `rules::classify` judges, and the budget charges, the
//! larger of the CPU time (Kubernetes reports none) and the container's wall time; a kernel ended
//! at its deadline is charged its whole limit. A pod whose container never started is a fault, not
//! a time limit. A pod the cluster refuses, or finds no node for, for want of room makes the
//! attempt report it ([`Attempted::no_room`]), and the check waits for room instead of faulting.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use k8s_openapi::api::core::v1::{Pod, PodSpec};
use qed_core::export_check::Request;
use qed_core::export_check::rules::Ended;
use qed_core::run::{StepKind, StepRecord, StepVerdict};
use qed_verify::env::KernelSpec;
use serde_json::json;

use super::seams::{Attempted, KernelJob, KernelRun, Kernels, Read};

/// Decision 1's caps on a request's canonical lines: 16 MiB for the export and 16 MiB for its
/// registry closure.
pub const MAX_LINES_BYTES: usize =
    qed_verify::kernel_export::MAX_EXPORT_BYTES + qed_verify::kernel_export::MAX_CLOSURE_BYTES;

/// The most a kernel's standard input may hold: the request carries at most [`MAX_LINES_BYTES`]
/// of canonical lines as JSON strings, and escaping at most doubles a canonical line (only `"` and
/// `\` need it).
pub const MAX_STDIN_BYTES: usize = qed_verify::kernel_export::MAX_REQUEST_BYTES;

/// The size limit of a kernel pod's `/tmp`: the request and the kernel input written from it, each
/// at most [`MAX_STDIN_BYTES`] (64 MiB).
pub const TMP_LIMIT: &str = "128Mi";

/// The CPU of a kernel pod's container, its request and its limit.
pub const KERNEL_CPU: &str = "1";

/// How long the worker waits for a kernel pod to start before its deadline counts: a node and its
/// images. Its deadline counts from its start.
pub const START_MARGIN: Duration = Duration::from_secs(600);

/// The `qed.so/step` of a kernel pod, which the cluster's admission policy keys on.
pub const STEP_LABEL: &str = "kernel";

/// The prefix of every kernel pod's name, and of no other pod's.
pub const NAME_PREFIX: &str = "qed-kernel-";

/// One counted kernel's export input as a one-shot command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneShot {
    /// The command, which reads its request from `/dev/stdin`
    /// (`qed-verify export-check --request /dev/stdin`).
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    /// The request (`qed.kernel-request/v1`).
    pub stdin: Vec<u8>,
}

/// How a counted kernel's export input runs as a one-shot command.
#[async_trait]
pub trait ExportInput: Send + Sync {
    /// The command of `kernel` for `read`'s canonical export under `request`, with `cpu` of CPU;
    /// or why there is none.
    async fn one_shot(
        &self,
        kernel: &KernelSpec,
        request: &Request,
        read: &Read,
        cpu: Duration,
    ) -> Result<OneShot, String>;
}

/// How a kernel pod ended, as the cluster reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PodEnd {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    /// `Completed`, `Error`, `OOMKilled`, …
    pub reason: Option<String>,
    /// The container's time from its start to its end, by the cluster's clock; `None` when the
    /// container never started.
    pub container_wall_ms: Option<u64>,
    /// The pod reached its deadline or the kernel reached its CPU limit.
    pub deadline_exceeded: bool,
    /// What the container wrote.
    pub log: Vec<u8>,
}

/// A single creation. A later pod by the same name must never supply its result or be deleted.
#[derive(Clone, Debug)]
pub struct Created {
    pub name: String,
    pub uid: String,
    /// The worker's original request, before admission or API defaults.
    pub requested: Arc<PodSpec>,
}

/// The cluster as kernel pods use it: bare pods in `qed-verify` and their attach stream.
#[async_trait]
pub trait PodCluster: Send + Sync {
    /// Make `pod`. A quota's refusal for want of room is a `room::NoRoom` in the error's chain.
    async fn create(&self, pod: &Pod) -> anyhow::Result<Created>;
    /// Wait for the container, write `input` once, close standard input and wait for its end.
    /// A pod no node had room for is a `room::NoRoom` in the error's chain.
    async fn run(&self, pod: &Created, input: &[u8], within: Duration) -> anyhow::Result<PodEnd>;
    /// Delete this creation, whatever it is doing.
    async fn delete(&self, pod: &Created);
    /// Remove old kernel pods a previous worker left behind, preserving runs still in progress.
    async fn reap_kernels(
        &self,
        _running: &std::collections::HashSet<String>,
    ) -> anyhow::Result<usize> {
        Ok(0)
    }
}

/// A check may be cancelled during the attach or watch. Normal completion awaits deletion.
/// On cancellation, make a best effort to delete the same UID before the worker stops.
struct InFlight {
    cluster: Arc<dyn PodCluster>,
    pod: Created,
    done: bool,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if !self.done
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let cluster = self.cluster.clone();
            let pod = self.pod.clone();
            handle.spawn(async move { cluster.delete(&pod).await });
        }
    }
}

/// Workers without a Kubernetes executor cannot run kernel pods.
pub struct NoPods;

#[async_trait]
impl PodCluster for NoPods {
    async fn create(&self, _: &Pod) -> anyhow::Result<Created> {
        anyhow::bail!("kernel pods require the Kubernetes executor")
    }
    async fn run(&self, _: &Created, _: &[u8], _: Duration) -> anyhow::Result<PodEnd> {
        anyhow::bail!("no kernel pods")
    }
    async fn delete(&self, _: &Created) {}
}

/// What a kernel pod is made with: the step pods' settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PodSettings {
    pub namespace: String,
    /// The verifier image by digest.
    pub image: String,
    pub runtime_class: String,
    /// Label and value of the QED Lean pool: its node selector and its taint.
    pub pool: (String, String),
    pub priority_class: Option<String>,
    pub pull_secret: Option<String>,
    /// What a kernel requests and may use of memory.
    pub memory: String,
}

impl PodSettings {
    pub fn of(s: &crate::kube::JobSettings) -> PodSettings {
        PodSettings {
            namespace: s.namespace.clone(),
            image: s.image.clone(),
            runtime_class: s.runtime_class.clone(),
            pool: s.pool.clone(),
            priority_class: s.priority_class.clone(),
            pull_secret: s.pull_secret.clone(),
            memory: s.step_memory.clone(),
        }
    }
}

/// The name of the pod of kernel step `idx` of run `run`.
pub fn pod_name(run: uuid::Uuid, idx: u32) -> String {
    format!("{NAME_PREFIX}{run}-{idx}")
}

/// The pod of one counted kernel of run `run` in `environment`, whose library image is `image`:
/// one container that runs `shot` with its standard input open once, one CPU, its memory, `/tmp`
/// of [`TMP_LIMIT`] and the library image read only; no volume claim, no token, no Secret but the
/// pull secret, no restart; a deadline of `limit` exactly.
pub fn kernel_pod(
    s: &PodSettings,
    name: &str,
    run: uuid::Uuid,
    environment: &str,
    image: &str,
    shot: &OneShot,
    limit: Duration,
) -> anyhow::Result<Pod> {
    anyhow::ensure!(
        name.starts_with(NAME_PREFIX) && name.len() <= 63,
        "{name} is not a kernel pod's name"
    );
    anyhow::ensure!(
        image.contains("@sha256:"),
        "the library image {image} is not pinned by digest"
    );
    let mut env: Vec<serde_json::Value> = shot
        .env
        .iter()
        .map(|(k, v)| json!({"name": k, "value": v}))
        .collect();
    if !shot.env.iter().any(|(k, _)| k == "HOME") {
        env.push(json!({"name": "HOME", "value": "/tmp"}));
    }
    let (key, value) = &s.pool;
    let mut spec = json!({
        "restartPolicy": "Never",
        "runtimeClassName": s.runtime_class,
        "automountServiceAccountToken": false,
        "enableServiceLinks": false,
        "nodeSelector": {key: value},
        "tolerations": [{"key": key, "operator": "Equal", "value": value, "effect": "NoSchedule"}],
        "activeDeadlineSeconds": limit.as_secs().max(1),
        "terminationGracePeriodSeconds": 5,
        "securityContext": {"runAsUser": 65534, "runAsGroup": 65534, "runAsNonRoot": true,
            "seccompProfile": {"type": "RuntimeDefault"}},
        "containers": [{
            "name": "kernel",
            "image": s.image,
            "imagePullPolicy": "IfNotPresent",
            "command": shot.argv,
            "env": env,
            "stdin": true,
            "stdinOnce": true,
            "tty": false,
            "resources": {
                "requests": {"cpu": KERNEL_CPU, "memory": s.memory},
                "limits": {"cpu": KERNEL_CPU, "memory": s.memory},
            },
            "securityContext": {"allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true,
                "privileged": false, "runAsNonRoot": true, "capabilities": {"drop": ["ALL"]},
                "seccompProfile": {"type": "RuntimeDefault"}},
            "volumeMounts": [
                {"name": "tmp", "mountPath": "/tmp"},
                {"name": "environment", "mountPath": crate::config::environment_root(environment),
                 "subPath": format!("opt/env/{environment}"), "readOnly": true},
            ],
        }],
        "volumes": [
            {"name": "tmp", "emptyDir": {"sizeLimit": TMP_LIMIT}},
            {"name": "environment", "image": {"reference": image, "pullPolicy": "IfNotPresent"}},
        ],
    });
    if let Some(p) = &s.priority_class {
        spec["priorityClassName"] = json!(p);
    }
    if let Some(p) = &s.pull_secret {
        spec["imagePullSecrets"] = json!([{"name": p}]);
    }
    Ok(serde_json::from_value(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": name,
            "namespace": s.namespace,
            "labels": {
                "app.kubernetes.io/name": "qed-verify-kernel",
                "app.kubernetes.io/part-of": "qed",
                "qed.so/step": STEP_LABEL,
                "qed.so/run": run.to_string(),
            },
        },
        "spec": spec,
    }))?)
}

/// The counted kernels of each environment, each run once in a one-shot kernel pod.
pub struct OneShotPods {
    pub cluster: Arc<dyn PodCluster>,
    pub settings: PodSettings,
    /// Each environment's counted kernels.
    pub kernels: BTreeMap<String, Vec<KernelSpec>>,
    /// Each environment's library image, pinned by digest.
    pub images: BTreeMap<String, String>,
    pub input: Arc<dyn ExportInput>,
}

impl OneShotPods {
    /// The pod of kernel step `idx`, its name and its command; or why there is none.
    async fn prepare(
        &self,
        job: &KernelJob<'_>,
        idx: u32,
        kernel: &KernelSpec,
        limit: Duration,
    ) -> Result<(OneShot, Pod), String> {
        let environment = &job.request.environment;
        let shot = self
            .input
            .one_shot(kernel, job.request, job.read, limit)
            .await?;
        if shot.stdin.len() > MAX_STDIN_BYTES {
            return Err(format!(
                "the request is {} bytes, more than a kernel's {MAX_STDIN_BYTES}",
                shot.stdin.len()
            ));
        }
        let image = self
            .images
            .get(environment)
            .ok_or_else(|| format!("{environment} has no library image on this worker"))?;
        let name = pod_name(job.run, idx);
        let pod = kernel_pod(
            &self.settings,
            &name,
            job.run,
            environment,
            image,
            &shot,
            limit,
        )
        .map_err(|e| format!("{e:#}"))?;
        Ok((shot, pod))
    }

    async fn one(
        &self,
        job: &KernelJob<'_>,
        idx: u32,
        kernel: &KernelSpec,
    ) -> (KernelRun, Option<crate::room::NoRoom>) {
        let name = format!("kernel:{}", kernel.name);
        let started_at = now();
        let limit = Duration::from_secs(job.limit.cpu_secs());
        let (shot, pod) = match self.prepare(job, idx, kernel, limit).await {
            Ok(p) => p,
            Err(reason) => {
                job.observer
                    .step_started(idx, &name, StepKind::Kernel, &[])
                    .await;
                let run = faulted(idx, &name, &started_at, reason);
                job.observer.step_finished(&run.step).await;
                return (run, None);
            }
        };
        job.observer
            .step_started(idx, &name, StepKind::Kernel, &shot.argv)
            .await;
        let began = Instant::now();
        let ended = async {
            // The observer write can take time. Check the lease immediately before creation.
            anyhow::ensure!(
                job.fence.as_ref().is_none_or(|f| f.holds()),
                "the check's lease may have run out, so no pod was made"
            );
            let mut active = InFlight {
                cluster: self.cluster.clone(),
                pod: self.cluster.create(&pod).await?,
                done: false,
            };
            let ended = self
                .cluster
                .run(&active.pod, &shot.stdin, limit + START_MARGIN)
                .await;
            self.cluster.delete(&active.pod).await;
            active.done = true;
            ended
        }
        .await;
        let end = match ended {
            Ok(end) => end,
            Err(e) => {
                let refusal = crate::room::no_room(&e).cloned();
                let run = faulted(idx, &name, &started_at, format!("{e:#}"));
                job.observer.step_finished(&run.step).await;
                return (run, refusal);
            }
        };
        if !end.log.is_empty() {
            job.observer.step_log(idx, &end.log).await;
        }
        let run = ended_run(
            idx,
            name,
            started_at,
            kernel,
            &self.settings,
            shot.argv,
            &end,
            began,
        );
        job.observer.step_finished(&run.step).await;
        (run, None)
    }
}

/// The record of a kernel pod that ended as `end`.
#[allow(clippy::too_many_arguments)]
fn ended_run(
    idx: u32,
    name: String,
    started_at: String,
    kernel: &KernelSpec,
    settings: &PodSettings,
    command: Vec<String>,
    end: &PodEnd,
    began: Instant,
) -> KernelRun {
    let oom = end.reason.as_deref() == Some("OOMKilled");
    let started = end.container_wall_ms.is_some();
    let signal = end.signal.or(oom.then_some(9));
    let exit_code = if signal.is_some() || !started {
        None
    } else {
        end.exit_code
    };
    let wall_ms = end
        .container_wall_ms
        .unwrap_or_else(|| u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX));
    // A deadline reached before the container started took none of the kernel's time.
    let timed_out = end.deadline_exceeded && started;
    let fault = oom || !started || (exit_code.is_none() && signal.is_none() && !timed_out);
    let reason = if oom {
        format!("used all of its {} of memory", settings.memory)
    } else if !started {
        "the pod ended before its container started".to_string()
    } else {
        String::new()
    };
    KernelRun {
        step: StepRecord {
            idx,
            name,
            kind: StepKind::Kernel,
            command,
            image: settings.image.clone(),
            sandbox: settings.runtime_class.clone(),
            started_at,
            finished_at: now(),
            wall_ms,
            cpu_ms: 0,
            peak_memory_bytes: 0,
            exit_code,
            signal,
            verdict: StepVerdict::Fault,
            counts: true,
            reason,
            log: None,
            outputs: outputs(kernel),
        },
        ended: Ended {
            exit_code,
            cpu_ms: 0,
            wall_ms: if started { wall_ms } else { 0 },
            timed_out,
            fault,
        },
        slot: None,
        finalize: None,
    }
}

#[async_trait]
impl Kernels for OneShotPods {
    async fn ready(&self, _: &Request) -> bool {
        true
    }

    async fn run(&self, job: KernelJob<'_>) -> Attempted {
        let Some(kernels) = self.kernels.get(&job.request.environment) else {
            return Attempted::default();
        };
        let runs = kernels
            .iter()
            .enumerate()
            .map(|(i, k)| self.one(&job, job.first_idx + i as u32, k));
        let mut done = Attempted::default();
        for (run, no_room) in futures::future::join_all(runs).await {
            done.runs.push(run);
            if done.no_room.is_none() {
                done.no_room = no_room;
            }
        }
        done
    }
}

/// The counted kernels of an environment: those whose verdict decides a run.
pub fn counted(kernels: &[KernelSpec]) -> Vec<KernelSpec> {
    kernels.iter().filter(|k| k.counts).cloned().collect()
}

pub(super) fn outputs(kernel: &KernelSpec) -> BTreeMap<String, serde_json::Value> {
    let mut outputs = BTreeMap::from([
        ("version".into(), kernel.version.clone().into()),
        ("from".into(), kernel.from.clone().into()),
        (
            "family".into(),
            kernel
                .family
                .as_ref()
                .unwrap_or(&kernel.name)
                .clone()
                .into(),
        ),
        ("own".into(), kernel.own.into()),
        (
            "standard_axioms_only".into(),
            kernel.standard_axioms_only.into(),
        ),
    ]);
    if let Some(input) = &kernel.export_input {
        outputs.insert("parser".into(), input.parser.id().into());
    }
    outputs
}

pub(super) fn faulted(idx: u32, name: &str, started_at: &str, reason: String) -> KernelRun {
    KernelRun {
        step: StepRecord {
            idx,
            name: name.to_string(),
            kind: StepKind::Kernel,
            command: Vec::new(),
            image: String::new(),
            sandbox: String::new(),
            started_at: started_at.to_string(),
            finished_at: now(),
            wall_ms: 0,
            cpu_ms: 0,
            peak_memory_bytes: 0,
            exit_code: None,
            signal: None,
            verdict: StepVerdict::Fault,
            counts: true,
            reason,
            log: None,
            outputs: BTreeMap::new(),
        },
        ended: Ended {
            fault: true,
            ..Ended::default()
        },
        slot: None,
        finalize: None,
    }
}

/// RFC 3339, UTC, seconds, as step records have it.
pub(crate) fn now() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check_run::tests::{read_of, request_in};
    use qed_core::export_check::rules::{KernelEnd, Limit, classify};
    use qed_verify::pipeline::NoObserver;
    use std::sync::Mutex;

    const LIBRARY: &str = "ghcr.io/stubbi/qed-env@sha256:1111111111111111111111111111111111111111111111111111111111111111";

    /// Makes no pod: answers each by its command's first word, as the cluster would, which reports
    /// no CPU time, only the container's wall time.
    #[derive(Default)]
    struct Pods {
        made: Mutex<Vec<Pod>>,
        sent: Mutex<Vec<(String, usize)>>,
        deleted: Mutex<Vec<String>>,
    }

    impl Pods {
        fn first_word(&self, name: &str) -> String {
            let made = self.made.lock().unwrap();
            let pod = made
                .iter()
                .find(|p| p.metadata.name.as_deref() == Some(name))
                .unwrap();
            let c = &pod.spec.as_ref().unwrap().containers[0];
            c.command.as_ref().unwrap()[0].clone()
        }
    }

    #[async_trait]
    impl PodCluster for Pods {
        async fn create(&self, pod: &Pod) -> anyhow::Result<Created> {
            let word = pod.spec.as_ref().unwrap().containers[0]
                .command
                .as_ref()
                .unwrap()[0]
                .clone();
            if word == "full" {
                return Err(anyhow::Error::new(crate::room::NoRoom::new(
                    "the quota allows no more pods",
                    Duration::ZERO,
                ))
                .context("kernel pod"));
            }
            self.made.lock().unwrap().push(pod.clone());
            Ok(Created {
                name: pod.metadata.name.clone().unwrap(),
                uid: "test".into(),
                requested: Arc::new(pod.spec.clone().unwrap()),
            })
        }
        async fn run(
            &self,
            pod: &Created,
            input: &[u8],
            within: Duration,
        ) -> anyhow::Result<PodEnd> {
            let name = &pod.name;
            self.sent.lock().unwrap().push((name.clone(), input.len()));
            assert_eq!(within, Duration::from_secs(30) + START_MARGIN);
            let log = b"checked\n".to_vec();
            Ok(match self.first_word(name).as_str() {
                "pending" => std::future::pending().await,
                "accept" => PodEnd {
                    exit_code: Some(0),
                    container_wall_ms: Some(1_300),
                    log,
                    ..PodEnd::default()
                },
                "reject" => PodEnd {
                    exit_code: Some(1),
                    container_wall_ms: Some(900),
                    ..PodEnd::default()
                },
                // Exit 0 after 45 s of the container's time: past its limit, whatever its exit.
                "silent" => PodEnd {
                    exit_code: Some(0),
                    container_wall_ms: Some(45_000),
                    ..PodEnd::default()
                },
                "slow" => PodEnd {
                    signal: Some(9),
                    deadline_exceeded: true,
                    container_wall_ms: Some(29_000),
                    ..PodEnd::default()
                },
                "oom" => PodEnd {
                    signal: Some(9),
                    reason: Some("OOMKilled".into()),
                    container_wall_ms: Some(2_000),
                    ..PodEnd::default()
                },
                // The deadline came while the images were pulled.
                "unstarted" => PodEnd {
                    deadline_exceeded: true,
                    ..PodEnd::default()
                },
                "nonode" => {
                    return Err(anyhow::Error::new(crate::room::NoRoom::for_no_node(
                        "no node has 1 CPU free",
                        Duration::from_secs(600),
                    )));
                }
                _ => anyhow::bail!("the cluster said no"),
            })
        }
        async fn delete(&self, pod: &Created) {
            self.deleted.lock().unwrap().push(pod.name.clone());
        }
    }

    struct ByName;

    #[async_trait]
    impl ExportInput for ByName {
        async fn one_shot(
            &self,
            k: &KernelSpec,
            _: &Request,
            read: &Read,
            cpu: Duration,
        ) -> Result<OneShot, String> {
            assert_eq!(cpu, Duration::from_secs(30));
            match k.name.as_str() {
                "missing" => Err("no export input".into()),
                "huge" => Ok(OneShot {
                    argv: vec![k.argv[0].clone()],
                    env: Vec::new(),
                    stdin: vec![b' '; MAX_STDIN_BYTES + 1],
                }),
                _ => Ok(OneShot {
                    argv: vec![k.argv[0].clone(), "--request".into(), "/dev/stdin".into()],
                    env: Vec::new(),
                    stdin: std::fs::read(&read.canonical).unwrap_or_default(),
                }),
            }
        }
    }

    fn kernel(name: &str, bin: &str) -> KernelSpec {
        serde_json::from_value(serde_json::json!({
            "name": name, "input": "export", "argv": [bin], "from": "test", "version": "1",
            "counts": true, "note": ""
        }))
        .unwrap()
    }

    fn settings() -> PodSettings {
        PodSettings {
            namespace: "qed-verify".into(),
            image: "ghcr.io/stubbi/qed-verify@sha256:2222".into(),
            runtime_class: "gvisor-qed".into(),
            pool: ("qed.so/pool".into(), "lean".into()),
            priority_class: Some("qed-verify".into()),
            pull_secret: None,
            memory: "4Gi".into(),
        }
    }

    fn pods(cluster: Arc<Pods>, env: &str, kernels: Vec<KernelSpec>) -> OneShotPods {
        OneShotPods {
            cluster,
            settings: settings(),
            kernels: BTreeMap::from([(env.to_string(), kernels)]),
            images: BTreeMap::from([(env.to_string(), LIBRARY.to_string())]),
            input: Arc::new(ByName),
        }
    }

    fn job<'a>(request: &'a Request, read: &'a Read, work: &'a std::path::Path) -> KernelJob<'a> {
        KernelJob {
            claim: None,
            request,
            read,
            limit: Limit::Check,
            work,
            run: uuid::Uuid::nil(),
            first_idx: 1,
            observer: &NoObserver,
            fence: None,
        }
    }

    fn volumes(pod: &Pod) -> serde_json::Value {
        serde_json::to_value(&pod.spec.as_ref().unwrap().volumes).unwrap()
    }

    #[test]
    fn a_kernel_pod_has_no_volume_claim_only_its_tmp_and_the_library_image() {
        let shot = OneShot {
            argv: vec!["/usr/local/bin/qed-verify".into(), "export-check".into()],
            env: Vec::new(),
            stdin: Vec::new(),
        };
        let run = uuid::Uuid::nil();
        let name = pod_name(run, 101);
        let limit = Duration::from_secs(30);
        let pod = kernel_pod(&settings(), &name, run, "v4.33.1-fc", LIBRARY, &shot, limit).unwrap();
        let v = serde_json::to_value(&pod).unwrap();
        assert!(!v.to_string().contains("persistentVolumeClaim"));
        assert_eq!(
            volumes(&pod),
            json!([
                {"name": "tmp", "emptyDir": {"sizeLimit": "128Mi"}},
                {"name": "environment", "image": {"reference": LIBRARY, "pullPolicy": "IfNotPresent"}},
            ])
        );
        let c = &v["spec"]["containers"][0];
        assert_eq!(c["stdin"], true);
        assert_eq!(c["stdinOnce"], true);
        assert_eq!(c["tty"], false);
        assert_eq!(c["resources"]["limits"]["cpu"], "1");
        assert_eq!(c["resources"]["requests"]["cpu"], "1");
        assert_eq!(c["securityContext"]["readOnlyRootFilesystem"], true);
        assert_eq!(c["volumeMounts"][1]["readOnly"], true);
        assert_eq!(v["spec"]["activeDeadlineSeconds"], 30);
        assert_eq!(v["spec"]["restartPolicy"], "Never");
        assert_eq!(v["spec"]["automountServiceAccountToken"], false);
        assert_eq!(v["metadata"]["labels"]["qed.so/step"], "kernel");
        assert!(v["spec"].get("imagePullSecrets").is_none());
        // The opt-in budget's longest kernel: its limit exactly, no floor.
        let long = kernel_pod(
            &settings(),
            &name,
            run,
            "v4.33.1-fc",
            LIBRARY,
            &shot,
            Duration::from_secs(1800),
        )
        .unwrap();
        assert_eq!(long.spec.unwrap().active_deadline_seconds, Some(1800));
        // The library image only by digest.
        assert!(
            kernel_pod(
                &settings(),
                &name,
                run,
                "v4.33.1-fc",
                "ghcr.io/stubbi/qed-env:latest",
                &shot,
                limit
            )
            .is_err()
        );
        // The `emptyDir` holds the request and the kernel input, each at most the stdin cap.
        assert_eq!(MAX_STDIN_BYTES, 64 << 20);
        assert_eq!(TMP_LIMIT, format!("{}Mi", (2 * MAX_STDIN_BYTES) >> 20));
    }

    #[tokio::test]
    async fn each_counted_kernel_runs_once_in_a_pod_of_its_own_judged_on_its_container_time() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = Arc::new(Pods::default());
        let request = request_in("v4.33.1-fc-9097e2f9");
        let steps = pods(
            cluster.clone(),
            &request.environment,
            vec![
                kernel("a", "accept"),
                kernel("b", "reject"),
                kernel("c", "slow"),
                kernel("d", "oom"),
                kernel("e", "error"),
                kernel("missing", "accept"),
                kernel("f", "silent"),
                kernel("g", "unstarted"),
                kernel("huge", "accept"),
            ],
        );
        let read = read_of(dir.path());
        let done = steps.run(job(&request, &read, dir.path())).await;
        assert!(done.no_room.is_none());
        let runs = done.runs;
        assert_eq!(runs.len(), 9);
        assert_eq!(runs[0].step.name, "kernel:a");
        assert_eq!(runs[0].step.idx, 1);
        assert_eq!(runs[0].ended.exit_code, Some(0));
        assert_eq!(runs[0].ended.wall_ms, 1_300);
        assert_eq!(runs[5].step.reason, "no export input");
        assert!(runs[8].step.reason.contains("more than a kernel's"));
        assert!(runs[7].step.reason.contains("before its container started"));
        let limit = Duration::from_secs(30);
        let judged: Vec<KernelEnd> = runs.iter().map(|r| classify(r.ended, limit)).collect();
        assert_eq!(
            judged,
            [
                KernelEnd::Accepted,
                KernelEnd::Rejected,
                KernelEnd::TimeLimit,
                KernelEnd::Fault,
                KernelEnd::Fault,
                KernelEnd::Fault,
                KernelEnd::TimeLimit,
                // A deadline reached while the images were pulled is no time limit.
                KernelEnd::Fault,
                KernelEnd::Fault,
            ]
        );
        assert_eq!(runs[6].ended.used_ms(limit), 45_000);
        assert_eq!(
            runs[2].ended.used_ms(limit),
            30_000,
            "ended at its deadline"
        );
        assert_eq!(runs[7].ended.used_ms(limit), 0);
        // One pod for each kernel with a command, each sent its request and deleted.
        let made = cluster.made.lock().unwrap().clone();
        assert_eq!(made.len(), 7);
        for pod in &made {
            assert!(!volumes(pod).to_string().contains("persistentVolumeClaim"));
            assert_eq!(pod.spec.as_ref().unwrap().active_deadline_seconds, Some(30));
        }
        let names: Vec<String> = made
            .iter()
            .map(|p| p.metadata.name.clone().unwrap())
            .collect();
        assert_eq!(names[0], pod_name(uuid::Uuid::nil(), 1));
        assert_eq!(cluster.sent.lock().unwrap().len(), 7);
        assert_eq!(*cluster.deleted.lock().unwrap(), names);
        // An environment without counted kernels runs nothing.
        let other = request_in("v4.36.0-core");
        assert!(
            steps
                .run(job(&other, &read, dir.path()))
                .await
                .runs
                .is_empty()
        );
    }

    #[tokio::test]
    async fn a_kernel_pod_the_cluster_has_no_room_for_makes_the_attempt_wait_for_room() {
        let dir = tempfile::tempdir().unwrap();
        for word in ["full", "nonode"] {
            let cluster = Arc::new(Pods::default());
            let request = request_in("v4.33.1-fc-9097e2f9");
            let steps = pods(
                cluster.clone(),
                &request.environment,
                vec![kernel("a", "accept"), kernel("b", word)],
            );
            let read = read_of(dir.path());
            let done = steps.run(job(&request, &read, dir.path())).await;
            assert!(done.no_room.is_some(), "{word}: no room is not a fault");
            assert_eq!(done.runs.len(), 2);
        }
    }

    #[tokio::test]
    async fn cancelling_a_check_deletes_its_pod() {
        use futures::FutureExt;
        let dir = tempfile::tempdir().unwrap();
        let cluster = Arc::new(Pods::default());
        let request = request_in("v4.33.1-fc-9097e2f9");
        let steps = pods(
            cluster.clone(),
            &request.environment,
            vec![kernel("a", "pending")],
        );
        let read = read_of(dir.path());
        assert!(
            steps
                .run(job(&request, &read, dir.path()))
                .now_or_never()
                .is_none()
        );
        tokio::task::yield_now().await;
        assert_eq!(
            *cluster.deleted.lock().unwrap(),
            [pod_name(uuid::Uuid::nil(), 1)]
        );
    }

    #[tokio::test]
    async fn no_pod_is_made_once_the_checks_lease_may_have_run_out() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = Arc::new(Pods::default());
        let request = request_in("v4.33.1-fc-9097e2f9");
        let steps = pods(
            cluster.clone(),
            &request.environment,
            vec![kernel("a", "accept")],
        );
        let read = read_of(dir.path());
        let fence = crate::kube::Fence::new(60);
        fence.revoke();
        let mut j = job(&request, &read, dir.path());
        j.fence = Some(fence);
        let done = steps.run(j).await;
        assert!(done.runs[0].ended.fault);
        assert!(cluster.made.lock().unwrap().is_empty());
    }
}
