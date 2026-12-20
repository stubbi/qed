//! What the executor asks of Kubernetes, behind a port, and the adapter that asks the API server.
//! The worker's Role in `qed-verify` allows exactly this: Jobs and claims (create, get, list,
//! watch, delete), reading pods and their logs, reading events, and reading the quota. Bare
//! kernel and slot pods also need create, attach and delete.

mod kernel_pods;
mod verifier_pin;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::io::{AsyncRead, AsyncReadExt};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Event, PersistentVolumeClaim, Pod, ResourceQuota};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use kube::api::{Api, DeleteParams, ListParams, LogParams, PostParams, PropagationPolicy};
use qed_verify::local::{Outcome, RUNTIME_ERROR_EXIT};
use tokio::sync::mpsc::Sender;

use crate::room::NoRoom;

/// Wait until `done` says something of the pod, by a watch from the pod as it is now.
pub(crate) async fn until<T>(
    pods: &Api<Pod>,
    name: &str,
    within: Duration,
    done: impl Fn(&Pod) -> Option<anyhow::Result<T>>,
) -> anyhow::Result<T> {
    use futures::{StreamExt, TryStreamExt};
    use kube::api::{WatchEvent, WatchParams};

    let deadline = tokio::time::Instant::now() + within;
    loop {
        let pod = pods.get(name).await?;
        if let Some(r) = done(&pod) {
            return r;
        }
        let version = pod.metadata.resource_version.clone().unwrap_or_default();
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        anyhow::ensure!(
            !left.is_zero(),
            "pod {name} did not get there in {within:?}"
        );
        let wp = WatchParams::default()
            .fields(&format!("metadata.name={name}"))
            .timeout(left.as_secs().clamp(1, 290) as u32);
        let mut events = pods.watch(&wp, &version).await?.boxed();
        let watched = tokio::time::timeout(left, async {
            while let Some(event) = events.try_next().await? {
                match event {
                    WatchEvent::Added(p) | WatchEvent::Modified(p) => {
                        if let Some(r) = done(&p) {
                            return Ok(Some(r));
                        }
                    }
                    WatchEvent::Deleted(_) => {
                        return Ok(Some(Err(anyhow::anyhow!("pod {name} was deleted"))));
                    }
                    WatchEvent::Bookmark(_) => {}
                    // An expired resource version: read the pod again.
                    WatchEvent::Error(_) => return Ok(None),
                }
            }
            Ok::<_, kube::Error>(None)
        })
        .await;
        match watched {
            Ok(Ok(Some(r))) => return r,
            Ok(Ok(None)) => {}
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => anyhow::bail!("pod {name} did not get there in {within:?}"),
        }
    }
}

/// A Job or a volume labelled `qed.so/run`, for reaping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Labelled {
    pub job: bool,
    pub name: String,
    pub run: String,
}

/// What one ResourceQuota allows and counts, by resource, in whole units: objects by number,
/// memory and storage in bytes, CPU in millicores (see [`amount`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Quota {
    pub hard: BTreeMap<String, i64>,
    pub used: BTreeMap<String, i64>,
}

/// A pod labelled with a run that the quota counts (one that has not ended), with what it counts
/// against each resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPod {
    pub run: String,
    pub counts: BTreeMap<String, i64>,
}

/// A Job of a run as a worker that takes the run up finds it (ADR 0053).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeptJob {
    pub name: String,
    pub uid: String,
    /// Its spec, as the API server returns it.
    pub spec: serde_json::Value,
    pub annotations: BTreeMap<String, String>,
    /// The node of its pod, once the pod is placed: of a pod the Job owns, by its UID.
    pub node: Option<String>,
    /// That pod ended: `Succeeded` or `Failed`.
    pub ended: bool,
}

/// Whether `pod` is the Job `job`'s, of UID `uid`: the Job controller's own reference to it.
pub fn owned_by(pod: &Pod, job: &str, uid: &str) -> bool {
    pod.metadata.owner_references.as_ref().is_some_and(|refs| {
        refs.iter().any(|r| {
            r.kind == "Job"
                && r.api_version == "batch/v1"
                && r.name == job
                && r.uid == uid
                && r.controller == Some(true)
        })
    })
}

/// How a Job's container ended, and the node its pod ran on when it was placed.
#[derive(Debug, Clone, Default)]
pub struct Ran {
    pub outcome: Outcome,
    pub node: Option<String>,
    /// How its container ended, as its pod's status said, when the worker read that: what
    /// [`outcome_of`] reads. The journal keeps it, so that a worker that takes the run up reads it
    /// with its own `outcome_of` (ADR 0053).
    pub ended: Option<k8s_openapi::api::core::v1::PodStatus>,
}

/// What [`outcome_of`] reads of a pod's status: its reason and its first container's state.
pub fn ended_status(pod: &Pod) -> Option<k8s_openapi::api::core::v1::PodStatus> {
    let status = pod.status.as_ref()?;
    Some(k8s_openapi::api::core::v1::PodStatus {
        reason: status.reason.clone(),
        container_statuses: Some(status.container_statuses.as_ref()?.first()?.clone())
            .map(|c| vec![c]),
        ..Default::default()
    })
}

#[async_trait]
pub trait Cluster: Send + Sync {
    /// The worker's configured verifier was just refused during a pin change.
    fn verifier_paused(&self) -> bool {
        false
    }

    /// A cooldown allows a new Job attempt but cannot validate cached evidence.
    fn verifier_denied(&self) -> bool {
        self.verifier_paused()
    }

    /// Create the volume; one that exists already is fine.
    async fn create_volume(&self, pvc: &PersistentVolumeClaim) -> anyhow::Result<()>;
    /// Delete the volume; one that is gone already is fine.
    async fn delete_volume(&self, name: &str) -> anyhow::Result<()>;
    /// Create the Job, send its pod's log to `log` while it runs, wait at most `wait`, and return
    /// how its container ended, from the API server, with the pod's node. The Job and its pod are
    /// deleted afterwards. The trusted fast-terminal flag changes only post-log polling.
    async fn run_job(
        &self,
        job: &Job,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran>;
    async fn delete_job(&self, name: &str) -> anyhow::Result<()>;
    /// [`Cluster::run_job`], keeping the Job and its pod after it ends, for the caller to delete:
    /// a step Job stays until its attempt is in the run's journal (ADR 0053). A cluster that
    /// cannot keep it deletes it as `run_job` does.
    async fn run_kept_job(
        &self,
        job: &Job,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        self.run_job(job, wait, log, fast_terminal_poll).await
    }
    /// Follow the Job `name` that exists already, as [`Cluster::run_job`] does once it made its
    /// Job: send its pod's log to `log` from the start the API keeps, wait at most `wait`, and
    /// return how it ended. The Job is kept.
    /// Only the Job of UID `uid` and a pod it owns count: one of the same name made since is
    /// another Job.
    async fn follow_job(
        &self,
        _name: &str,
        _uid: &str,
        _wait: Duration,
        _log: &Sender<Vec<u8>>,
        _fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        anyhow::bail!("this cluster cannot follow a Job another worker made")
    }
    /// The Jobs labelled with the run `run`, with their UIDs, specs and annotations, and the nodes
    /// of the pods they own.
    async fn jobs_of_run(&self, _run: &str) -> anyhow::Result<Vec<KeptJob>> {
        anyhow::bail!("this cluster cannot list a run's Jobs")
    }
    /// Delete the Job `name` of UID `uid` and wait until neither it nor a pod it owns is left, so
    /// that nothing it runs still reads or writes the run's volume. A Job of the same name made
    /// since is another Job: it is not deleted, and its pod does not count.
    async fn remove_job(&self, name: &str, _uid: &str) -> anyhow::Result<()> {
        self.delete_job(name).await
    }
    /// Whether the pod the Job `name` of UID `uid` owns ended or is gone.
    async fn job_ended(&self, _name: &str, _uid: &str) -> anyhow::Result<bool> {
        Ok(true)
    }
    /// The node the pod of the Job `job` is placed on, once it is: a pod the Job of UID `uid` owns,
    /// or without `uid`, one the Job of that name owns now. Read while the Job runs, so that the
    /// run's other pods can go there too; `None` where the cluster cannot say.
    async fn node_of(&self, _job: &str, _uid: Option<&str>) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// Every Job and volume labelled with a run.
    async fn labelled(&self) -> anyhow::Result<Vec<Labelled>>;
    /// The namespace's ResourceQuotas, as the API server counts them.
    async fn quotas(&self) -> anyhow::Result<Vec<Quota>>;
    /// The pods labelled with a run that the quotas count: those that have not ended.
    async fn run_pods(&self) -> anyhow::Result<Vec<RunPod>>;
    /// One optional bounded namespace snapshot for a scheduling hint. An incomplete list
    /// is unavailable; never use a prefix as a complete observation.
    async fn placement_pods(&self) -> anyhow::Result<Option<Vec<Pod>>> {
        Ok(None)
    }
}

/// How long the adapter waits on the cluster.
#[derive(Debug, Clone, Copy)]
struct Patience {
    /// How long a Job may be without a pod before its `FailedCreate` events are read.
    create: Duration,
    /// How long a step's pod may wait for room (a quota, a node) before the run goes back to the
    /// queue: the Job's startup margin, after which the step would not get its full time.
    placement: Duration,
    /// Between two looks at a Job.
    poll: Duration,
}

const PATIENCE: Patience = Patience {
    create: Duration::from_secs(30),
    placement: super::spec::JOB_STARTUP_MARGIN,
    poll: Duration::from_secs(2),
};

pub struct KubeCluster {
    client: kube::Client,
    jobs: Api<Job>,
    pods: Api<Pod>,
    claims: Api<PersistentVolumeClaim>,
    events: Api<Event>,
    quotas: Api<ResourceQuota>,
    patience: Patience,
    verifier_pin: verifier_pin::VerifierPin,
}

impl KubeCluster {
    pub fn new(client: kube::Client, namespace: &str) -> KubeCluster {
        KubeCluster {
            client: client.clone(),
            jobs: Api::namespaced(client.clone(), namespace),
            pods: Api::namespaced(client.clone(), namespace),
            claims: Api::namespaced(client.clone(), namespace),
            events: Api::namespaced(client.clone(), namespace),
            quotas: Api::namespaced(client, namespace),
            patience: PATIENCE,
            verifier_pin: Default::default(),
        }
    }

    pub(super) fn with_verifier(mut self, image: &str) -> Self {
        self.verifier_pin = verifier_pin::VerifierPin::new(image);
        self
    }

    /// Why the Job cannot make its pod, from its events (an admission policy, the quota).
    async fn create_failure(&self, job: &str, receipt_uid: Option<&str>) -> Option<Event> {
        let lp = ListParams::default().fields(&format!(
            "involvedObject.kind=Job,involvedObject.name={job},reason=FailedCreate"
        ));
        let mut events = self.events.list(&lp).await.ok()?.items;
        // A list is not chronological. Prefer the latest observation of this Job over a
        // previous use of its name. Without a match, retain the old diagnostic fallback.
        if let Some(uid) = receipt_uid.filter(|uid| !uid.is_empty())
            && let Some((index, _)) = events
                .iter()
                .enumerate()
                .filter(|(_, e)| e.involved_object.uid.as_deref() == Some(uid))
                .max_by_key(|(_, e)| {
                    e.series
                        .as_ref()
                        .and_then(|s| s.last_observed_time.as_ref().map(|t| t.0))
                        .or_else(|| e.last_timestamp.as_ref().map(|t| t.0))
                        .or_else(|| e.event_time.as_ref().map(|t| t.0))
                        .or_else(|| e.metadata.creation_timestamp.as_ref().map(|t| t.0))
                })
        {
            return Some(events.swap_remove(index));
        }
        events.pop()
    }

    fn job_failed(j: &Job) -> Option<(bool, String)> {
        let c = j.status.as_ref()?.conditions.as_ref()?;
        let f = c
            .iter()
            .find(|c| c.type_ == "Failed" && c.status == "True")?;
        let reason = f.reason.clone().unwrap_or_default();
        Some((
            reason == "DeadlineExceeded",
            format!("{reason}: {}", f.message.clone().unwrap_or_default()),
        ))
    }

    /// What holds the Job's pod back, from the pod and its events. `seen` is the pod as last seen
    /// waiting: the Job's own deadline deletes its pod, often just before the worker looks.
    async fn not_started(&self, job: &str, seen: Option<&Pod>) -> String {
        let pod = match (self.the_pod(job).await, seen) {
            (Ok(Some(pod)), _) => pod,
            (_, Some(pod)) => pod.clone(),
            (Ok(None), None) => return self.no_pod(job, None).await,
            (Err(e), None) => return self.no_pod(job, Some(e.to_string())).await,
        };
        let name = pod.metadata.name.clone().unwrap_or_default();
        let lp = ListParams::default().fields(&format!(
            "involvedObject.kind=Pod,involvedObject.name={name}"
        ));
        let events = self
            .events
            .list(&lp)
            .await
            .map(|l| l.items)
            .unwrap_or_default();
        held_by(&pod, &events)
    }

    /// What a Job without a pod says about it: its status, its newest events, and any error from
    /// the API on the way, so a run page can name the cause without access to the cluster.
    async fn no_pod(&self, job: &str, pods_error: Option<String>) -> String {
        let mut parts = Vec::new();
        if let Some(e) = pods_error {
            parts.push(format!("its pods could not be listed: {}", clip(&e, 160)));
        }
        match self.jobs.get(job).await {
            Ok(j) => parts.push(job_status(&j)),
            Err(e) => parts.push(format!(
                "the Job could not be read: {}",
                clip(&e.to_string(), 160)
            )),
        }
        let lp = ListParams::default().fields(&format!(
            "involvedObject.kind=Job,involvedObject.name={job}"
        ));
        match self.events.list(&lp).await {
            Ok(l) => parts.push(newest_events(&l.items, 2)),
            Err(e) => parts.push(format!(
                "its events could not be read: {}",
                clip(&e.to_string(), 160)
            )),
        }
        clip(&format!("no pod was created; {}", parts.join("; ")), 600)
    }

    async fn the_pod(&self, job: &str) -> anyhow::Result<Option<Pod>> {
        self.the_pod_of(job, None).await
    }

    /// The pod of the Job `job`; with `uid`, only one that the Job of that UID owns.
    async fn the_pod_of(&self, job: &str, uid: Option<&str>) -> anyhow::Result<Option<Pod>> {
        let lp = ListParams::default().labels(&format!("batch.kubernetes.io/job-name={job}"));
        Ok(self
            .pods
            .list(&lp)
            .await?
            .items
            .into_iter()
            .find(|p| uid.is_none_or(|uid| owned_by(p, job, uid))))
    }

    /// The pod the Job `job` of UID `uid` owns; without `uid`, the pod the Job of that name owns
    /// now. `None` when there is none, or no such Job.
    async fn owned_pod(&self, job: &str, uid: Option<&str>) -> anyhow::Result<Option<Pod>> {
        let uid = match uid {
            Some(uid) => uid.to_string(),
            None => match self.jobs.get(job).await {
                Ok(j) => match j.metadata.uid {
                    Some(uid) => uid,
                    None => return Ok(None),
                },
                Err(e) if gone(&e) => return Ok(None),
                Err(e) => return Err(e.into()),
            },
        };
        self.the_pod_of(job, Some(&uid)).await
    }

    /// [`Self::wait_owned`] for any pod of the Job, without how it ended: what the tests read.
    #[cfg(test)]
    async fn wait(
        &self,
        name: &str,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        submission: Option<(&Job, &Job)>,
        fast_terminal_poll: bool,
    ) -> anyhow::Result<Outcome> {
        self.wait_owned(name, wait, log, submission, fast_terminal_poll, None)
            .await
            .map(|(outcome, _)| outcome)
    }

    /// [`Self::wait`], counting with `owner` only the Job of that UID and a pod it owns, with how
    /// its container ended ([`ended_status`]).
    async fn wait_owned(
        &self,
        name: &str,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        submission: Option<(&Job, &Job)>,
        fast_terminal_poll: bool,
        owner: Option<&str>,
    ) -> anyhow::Result<(Outcome, Option<k8s_openapi::api::core::v1::PodStatus>)> {
        let mut observed = super::timing::Observed::default();
        if let Some((_, created)) = submission {
            observed.job(created);
        }
        let spread = submission
            .and_then(|(sent, created)| super::first_spread::Readback::new(sent, created));
        let mut outcome = self
            .wait_observed(
                name,
                wait,
                log,
                &mut observed,
                fast_terminal_poll,
                spread.as_ref(),
                None,
                owner,
                owner.or_else(|| submission?.1.metadata.uid.as_deref()),
            )
            .await?;
        outcome.kubernetes_pod_timing = Some(observed.finish());
        Ok((outcome, observed.ended.take()))
    }

    async fn wait_strict(
        &self,
        sent: &Job,
        created: &Job,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        let mut strict = super::strict_dependency::Readback::new(sent, created)?;
        let name = sent
            .metadata
            .name
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("strict Job name missing"))?;
        let mut observed = super::timing::Observed::default();
        observed.job(created);
        let spread = super::first_spread::Readback::new(sent, created);
        let mut outcome = self
            .wait_observed(
                name,
                wait,
                log,
                &mut observed,
                fast_terminal_poll,
                spread.as_ref(),
                Some(&mut strict),
                None,
                created.metadata.uid.as_deref(),
            )
            .await?;
        let mut timing = observed.finish();
        timing.strict_dependency_readback = strict.terminal;
        outcome.kubernetes_pod_timing = Some(timing);
        Ok(Ran {
            outcome,
            node: strict.node,
            ended: observed.ended,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn wait_observed(
        &self,
        name: &str,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        observed: &mut super::timing::Observed,
        fast_terminal_poll: bool,
        spread: Option<&super::first_spread::Readback>,
        mut strict: Option<&mut super::strict_dependency::Readback>,
        // The UID of the Job followed: only it and a pod it owns count.
        owner: Option<&str>,
        // Even fresh Jobs need the server receipt to attribute a pin denial.
        receipt_uid: Option<&str>,
    ) -> anyhow::Result<Outcome> {
        let started = Instant::now();
        let deadline = started + wait;
        let mut waiting: Option<Pod> = None;
        // Waiting for a pod that runs (or already ended).
        let pod_name = loop {
            if Instant::now() > deadline {
                // The step never ran, so this is the cluster's fault: say what held it.
                let why = self.not_started(name, waiting.as_ref()).await;
                return Ok(Outcome {
                    log_incomplete: true,
                    log_transport_interrupted: true,
                    sandbox_error: Some(format!(
                        "its pod did not start within {}: {why}",
                        minutes(wait)
                    )),
                    wall_ms: started.elapsed().as_millis() as u64,
                    ..Default::default()
                });
            }
            // Read the Job first so a failure cannot take precedence over a stale Pod listing.
            // The newer Pod status can still supply the process exit and retained log.
            let (job, pod) = if let Some(strict) = strict.as_deref_mut() {
                let (job, pod) = strict
                    .read(
                        &self.client,
                        self.jobs.resource_url(),
                        self.pods.resource_url(),
                        deadline,
                    )
                    .await?;
                (Some(job), pod)
            } else {
                let job = self.jobs.get(name).await.ok();
                if let (Some(uid), Some(job)) = (owner, &job) {
                    anyhow::ensure!(
                        job.metadata.uid.as_deref() == Some(uid),
                        "the Job {name} is another Job than the one followed"
                    );
                }
                (job, self.the_pod_of(name, owner).await?)
            };
            let job_failure = job.as_ref().and_then(|job| {
                observed.job(job);
                Self::job_failed(job)
            });
            match pod {
                None => {
                    if started.elapsed() > self.patience.create
                        && let Some(event) = self.create_failure(name, receipt_uid).await
                        && let Some(message) = event.message.as_deref()
                    {
                        if waiting.is_none()
                            && job_failure.is_none()
                            && let (Some(job), Some(uid)) = (&job, receipt_uid)
                            && self.verifier_pin.pause_if_changed(
                                name,
                                uid,
                                job,
                                &event,
                                Instant::now(),
                            )
                        {
                            tracing::warn!(
                                job = name,
                                "verifier pin changed; pausing verification claims"
                            );
                            return Err(NoRoom::new(
                                "the cluster refused this worker's verifier after an image pin change",
                                started.elapsed(),
                            )
                            .into());
                        }
                        let why: String = message.chars().take(500).collect();
                        // The Job controller makes the pod once the quota has room again.
                        if !exceeded_quota(&why) {
                            return Ok(Outcome {
                                sandbox_error: Some(format!(
                                    "the cluster refused the step's pod: {why}"
                                )),
                                wall_ms: started.elapsed().as_millis() as u64,
                                ..Default::default()
                            });
                        }
                        if started.elapsed() > self.patience.placement {
                            return Err(NoRoom::new(
                                format!(
                                    "the cluster refused the step's pod for {}: {why}",
                                    minutes(self.patience.placement)
                                ),
                                started.elapsed(),
                            )
                            .into());
                        }
                    }
                }
                Some(p) => {
                    observed.pod(&p);
                    if let Some(why) = start_failure(&p) {
                        return Ok(Outcome {
                            sandbox_error: Some(format!(
                                "the step's container did not start: {why}"
                            )),
                            wall_ms: started.elapsed().as_millis() as u64,
                            ..Default::default()
                        });
                    }
                    let phase = p
                        .status
                        .as_ref()
                        .and_then(|s| s.phase.clone())
                        .unwrap_or_default();
                    if phase != "Pending" {
                        // Keep the existing wait behavior even without a phase, but absence
                        // cannot establish when a non-Pending Pod was observed.
                        if !phase.is_empty() {
                            observed.api_wait_until_non_pending_ms =
                                Some(started.elapsed().as_millis() as u64);
                        }
                        break p.metadata.name.unwrap_or_default();
                    }
                    if started.elapsed() > self.patience.placement
                        && let Some((why, memory)) = no_node(&p).or_else(|| {
                            spread
                                .and_then(|rule| rule.blocked(&p))
                                .map(|message| (clip(message, 240), false))
                        })
                    {
                        let why = format!(
                            "no node had room for the step's pod for {}: {why}",
                            minutes(self.patience.placement)
                        );
                        // The scheduler found no node with the memory the pod asks for. Too little
                        // CPU, too many pods or volumes, or a spread rule that blocks it, say
                        // nothing of its memory.
                        return Err(if memory {
                            NoRoom::for_no_node(why, started.elapsed())
                        } else {
                            NoRoom::new(why, started.elapsed())
                        }
                        .into());
                    }
                    waiting = Some(p);
                }
            }
            // The pod has not run, so the step did not either.
            if let Some((timed_out, why)) = job_failure {
                let error = if timed_out {
                    format!(
                        "its pod did not start before the Job's deadline: {}",
                        self.not_started(name, waiting.as_ref()).await
                    )
                } else {
                    format!("the Job failed before its step ran: {why}")
                };
                return Ok(Outcome {
                    log_incomplete: true,
                    log_transport_interrupted: true,
                    sandbox_error: Some(error),
                    wall_ms: started.elapsed().as_millis() as u64,
                    ..Default::default()
                });
            }
            tokio::time::sleep(self.patience.poll).await;
        };
        let log_started = Instant::now();
        let lp = LogParams {
            follow: true,
            // A selected main-step result can be read only from the exact named container.
            container: strict.as_ref().map(|_| "step".into()),
            ..Default::default()
        };
        // The API starts at the latest retained log file. Even a clean EOF cannot certify stdout
        // from before rotation. Keep the bytes it returns and get the verdict from pod status.
        let log_eof =
            tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), async {
                match self.pods.log_stream(&pod_name, &lp).await {
                    Ok(stream) => follow_pod_logs(stream, log).await,
                    Err(_) => false,
                }
            })
            .await
            .unwrap_or(false);
        observed.log_follow_elapsed_ms = Some(log_started.elapsed().as_millis() as u64);
        let status_poll_started = Instant::now();
        let mut rapid_sleeps = 0;
        loop {
            let p = if let Some(strict) = strict.as_deref_mut() {
                let (job, pod) = strict
                    .read(
                        &self.client,
                        self.jobs.resource_url(),
                        self.pods.resource_url(),
                        deadline,
                    )
                    .await?;
                observed.job(&job);
                pod.ok_or_else(|| anyhow::anyhow!("strict dependency terminal Pod absent"))?
            } else {
                let p = self.pods.get(&pod_name).await?;
                if let Some(uid) = owner {
                    anyhow::ensure!(
                        owned_by(&p, name, uid),
                        "the pod {pod_name} is not the followed Job's"
                    );
                }
                p
            };
            observed.pod(&p);
            let phase = p
                .status
                .as_ref()
                .and_then(|s| s.phase.clone())
                .unwrap_or_default();
            if phase == "Succeeded" || phase == "Failed" {
                observed.terminal_status_poll_elapsed_ms =
                    Some(status_poll_started.elapsed().as_millis() as u64);
                let outcome = outcome_of(&p, started.elapsed().as_millis() as u64, log_eof);
                observed.ended = ended_status(&p);
                if let Some(strict) = strict.as_deref_mut() {
                    strict.finish(&p, &outcome)?;
                }
                return Ok(outcome);
            }
            if Instant::now() > deadline {
                observed.terminal_status_poll_elapsed_ms =
                    Some(status_poll_started.elapsed().as_millis() as u64);
                return Ok(Outcome {
                    timed_out: true,
                    log_incomplete: true,
                    log_transport_interrupted: !log_eof,
                    wall_ms: started.elapsed().as_millis() as u64,
                    ..Default::default()
                });
            }
            tokio::time::sleep(super::terminal_poll::delay(
                fast_terminal_poll && log_eof,
                &mut rapid_sleeps,
                status_poll_started.elapsed(),
            ))
            .await;
        }
    }
}

const POD_LOG_CHUNK_BYTES: usize = 16 * 1024;

/// Keep the raw log stream for hashing and leave framing and display to the receiver.
async fn follow_pod_logs(stream: impl AsyncRead, log: &Sender<Vec<u8>>) -> bool {
    futures::pin_mut!(stream);
    let mut buffer = [0; POD_LOG_CHUNK_BYTES];
    loop {
        match stream.read(&mut buffer).await {
            Ok(0) => return true,
            Ok(n) => {
                if log.send(buffer[..n].to_vec()).await.is_err() {
                    return false;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

/// `s` cut to `n` characters, with an ellipsis when it was longer.
fn clip(s: &str, n: usize) -> String {
    let s = s.trim();
    match s.char_indices().nth(n) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// A Job's counts, conditions and suspension, in one line.
fn job_status(j: &Job) -> String {
    let st = j.status.as_ref();
    let mut s = format!(
        "the Job has {} active, {} succeeded, {} failed pods",
        st.and_then(|s| s.active).unwrap_or(0),
        st.and_then(|s| s.succeeded).unwrap_or(0),
        st.and_then(|s| s.failed).unwrap_or(0)
    );
    if j.spec.as_ref().and_then(|s| s.suspend) == Some(true) {
        s.push_str(" and is suspended");
    }
    let conditions: Vec<String> = st
        .and_then(|s| s.conditions.as_ref())
        .map(|c| {
            c.iter()
                .filter(|c| c.status == "True")
                .map(|c| match c.reason.as_deref() {
                    Some(r) => format!("{} ({r})", c.type_),
                    None => c.type_.clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    if !conditions.is_empty() {
        s.push_str(&format!(", conditions {}", conditions.join(", ")));
    }
    s
}

/// The newest `n` events, newest first, as `reason: message`.
fn newest_events(events: &[Event], n: usize) -> String {
    if events.is_empty() {
        return "the cluster recorded no event for it".into();
    }
    let mut e: Vec<&Event> = events.iter().collect();
    e.sort_by_key(|e| std::cmp::Reverse(e.last_timestamp.as_ref().map(|t| t.0)));
    let shown: Vec<String> = e
        .iter()
        .take(n)
        .map(|e| {
            format!(
                "{}: {}",
                e.reason.as_deref().unwrap_or("Event"),
                clip(e.message.as_deref().unwrap_or(""), 200)
            )
        })
        .collect();
    format!("its events: {}", shown.join(" | "))
}

fn minutes(d: Duration) -> String {
    match d.as_secs().div_ceil(60) {
        1 => "1 minute".into(),
        n => format!("{n} minutes"),
    }
}

/// Why a pod that should have started has not: its scheduling condition, its container's waiting
/// reason and its newest warning, for the run page. At most 600 characters.
fn held_by(p: &Pod, events: &[Event]) -> String {
    let mut parts = Vec::new();
    let status = p.status.as_ref();
    if let Some(c) = status.and_then(|s| s.conditions.as_ref()).and_then(|c| {
        c.iter()
            .find(|c| c.type_ == "PodScheduled" && c.status == "False")
    }) {
        parts.push(format!(
            "not scheduled ({}): {}",
            c.reason.as_deref().unwrap_or("no reason"),
            clip(c.message.as_deref().unwrap_or(""), 240)
        ));
    }
    if let Some(w) = status
        .and_then(|s| s.container_statuses.as_ref())
        .and_then(|c| c.first())
        .and_then(|c| c.state.as_ref())
        .and_then(|s| s.waiting.as_ref())
    {
        let reason = w.reason.as_deref().unwrap_or("Waiting");
        match w.message.as_deref().filter(|m| !m.trim().is_empty()) {
            Some(m) => parts.push(format!("container {reason}: {}", clip(m, 160))),
            None => parts.push(format!("container {reason}")),
        }
    }
    let newest = events
        .iter()
        .filter(|e| e.type_.as_deref() == Some("Warning"))
        .max_by_key(|e| e.last_timestamp.as_ref().map(|t| t.0));
    if let Some(e) = newest {
        parts.push(format!(
            "{}: {}",
            e.reason.as_deref().unwrap_or("Warning"),
            clip(e.message.as_deref().unwrap_or(""), 240)
        ));
    }
    if parts.is_empty() {
        let phase = status.and_then(|s| s.phase.as_deref()).unwrap_or("Pending");
        parts.push(format!(
            "the pod stayed {phase} and the cluster gave no reason"
        ));
    }
    clip(&parts.join("; "), 600)
}

/// Whether the API server's message is a ResourceQuota's refusal for lack of room: room that
/// another run may free. A request larger than the quota's whole limit never fits, and other quota
/// refusals (a missing limit, a quota not counted yet) are the request's own fault.
fn exceeded_quota(message: &str) -> bool {
    message.contains("exceeded quota") && !never_fits(message)
}

/// Whether the quota's message asks for more of some resource than the quota allows at all:
/// `requested: requests.memory=90Gi, used: …, limited: requests.memory=80Gi`.
fn never_fits(message: &str) -> bool {
    let list = |from: &str, to: &str| -> BTreeMap<String, i64> {
        let Some(start) = message.find(from).map(|i| i + from.len()) else {
            return BTreeMap::new();
        };
        let rest = &message[start..];
        let rest = rest.find(to).map_or(rest, |end| &rest[..end]);
        rest.split(',')
            .filter_map(|item| {
                let (k, v) = item.trim().split_once('=')?;
                let v = v.split_whitespace().next()?.trim_end_matches(['"', '.']);
                Some((k.to_string(), amount(k, v)?))
            })
            .collect()
    };
    let requested = list("requested: ", ", used: ");
    let limited = list("limited: ", "\n");
    requested
        .iter()
        .any(|(k, r)| limited.get(k).is_some_and(|l| r > l))
}

/// `value` of quota resource `resource` in whole units: CPU in millicores, everything else in
/// units (bytes for memory and storage). `None` for a value that is not a Kubernetes quantity.
pub(crate) fn amount(resource: &str, value: &str) -> Option<i64> {
    let value = value.trim();
    let digits = value
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(value.len());
    let (number, suffix) = value.split_at(digits);
    let number: f64 = number.parse().ok()?;
    let scale = match suffix {
        "" => 1.0,
        "m" => 1e-3,
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "Ki" => 1024.0,
        "Mi" => 1024.0 * 1024.0,
        "Gi" => 1024.0 * 1024.0 * 1024.0,
        "Ti" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let unit = if resource.ends_with("cpu") { 1e3 } else { 1.0 };
    let whole = (number * scale * unit).ceil();
    (whole.is_finite() && whole < i64::MAX as f64).then_some(whole as i64)
}

/// `e` as [`NoRoom`] when a quota had no room for `what`, else as it is.
fn refused(e: kube::Error, what: &str) -> anyhow::Error {
    match e {
        kube::Error::Api(s) if s.code == 403 && exceeded_quota(&s.message) => NoRoom::new(
            format!("the cluster refused {what}: {}", clip(&s.message, 400)),
            Duration::ZERO,
        )
        .into(),
        e => e.into(),
    }
}

/// The scheduler's message when no node has room for the pod: too little CPU, memory or disk
/// left, or too many pods or volumes on every node that may take it; and whether it names too
/// little memory. A pod that no node may take (a taint, a selector) does not wait for room, and is
/// not named here.
fn no_node(p: &Pod) -> Option<(String, bool)> {
    let c = p
        .status
        .as_ref()?
        .conditions
        .as_ref()?
        .iter()
        .find(|c| c.type_ == "PodScheduled" && c.status == "False")?;
    let m = c.message.as_deref()?;
    (c.reason.as_deref() == Some("Unschedulable")
        && ["Insufficient ", "Too many pods", "exceed max volume count"]
            .iter()
            .any(|s| m.contains(s)))
    .then(|| (clip(m, 240), m.contains("Insufficient memory")))
}

/// What one ResourceQuota allows and counts, from its status: what the API server enforces.
pub(crate) fn quota_of(q: &ResourceQuota) -> Option<Quota> {
    let amounts = |m: &BTreeMap<String, Quantity>| {
        m.iter()
            .filter_map(|(k, v)| Some((k.clone(), amount(k, &v.0)?)))
            .collect::<BTreeMap<_, _>>()
    };
    let status = q.status.as_ref()?;
    Some(Quota {
        hard: amounts(status.hard.as_ref()?),
        used: status.used.as_ref().map(amounts).unwrap_or_default(),
    })
}

/// What a pod that has not ended counts against a quota: itself, and its containers' requests and
/// limits of memory and CPU. `None` for a pod that has ended, which the quota no longer counts.
fn run_pod(p: &Pod) -> Option<RunPod> {
    let phase = p.status.as_ref().and_then(|s| s.phase.as_deref());
    if matches!(phase, Some("Succeeded" | "Failed")) {
        return None;
    }
    let run = p.metadata.labels.as_ref()?.get("qed.so/run")?.clone();
    let mut counts = BTreeMap::from([("pods".to_string(), 1), ("count/pods".to_string(), 1)]);
    for c in p
        .spec
        .as_ref()
        .map(|s| s.containers.as_slice())
        .unwrap_or_default()
    {
        let Some(r) = &c.resources else { continue };
        for (kind, values) in [("requests", &r.requests), ("limits", &r.limits)] {
            for (name, q) in values.iter().flatten() {
                if name != "memory" && name != "cpu" {
                    continue;
                }
                let key = format!("{kind}.{name}");
                let Some(v) = amount(&key, &q.0) else {
                    continue;
                };
                *counts.entry(key).or_default() += v;
                if kind == "requests" {
                    *counts.entry(name.clone()).or_default() += v;
                }
            }
        }
    }
    Some(RunPod { run, counts })
}

/// A container that cannot start, as its waiting reason says. Image pulls are given time.
fn start_failure(p: &Pod) -> Option<String> {
    let w = p
        .status
        .as_ref()?
        .container_statuses
        .as_ref()?
        .first()?
        .state
        .as_ref()?
        .waiting
        .as_ref()?;
    let reason = w.reason.as_deref()?;
    matches!(
        reason,
        "CreateContainerConfigError"
            | "CreateContainerError"
            | "InvalidImageName"
            | "RunContainerError"
    )
    .then(|| format!("{reason}: {}", w.message.clone().unwrap_or_default()))
}

/// How a finished pod's container ended, from its status: exit code, or signal (`OOMKilled` is
/// signal 9), or the pod's deadline. Exit code 128 with no reason but `Error` is also the cluster's
/// runtime's report of a memory kill (`RUNTIME_ERROR_EXIT`). API log completeness remains
/// unverified.
pub fn outcome_of(pod: &Pod, wall_ms: u64, log_eof: bool) -> Outcome {
    let term = pod
        .status
        .as_ref()
        .and_then(|s| s.container_statuses.as_ref())
        .and_then(|c| c.first())
        .and_then(|c| c.state.as_ref())
        .and_then(|s| s.terminated.as_ref());
    let deadline =
        pod.status.as_ref().and_then(|s| s.reason.as_deref()) == Some("DeadlineExceeded");
    match term {
        Some(t) => {
            let oom = t.reason.as_deref() == Some("OOMKilled");
            let signal = t.signal.or(if oom { Some(9) } else { None });
            // containerd's reason for an exit code other than 0 is `Error`, unless it knows more.
            // A task that never started also ends with 128, as `StartError`: no process of the
            // step ran, so none used memory.
            let runtime_error_exit = signal.is_none()
                && t.exit_code == RUNTIME_ERROR_EXIT
                && matches!(t.reason.as_deref(), None | Some("Error"));
            let container_wall_ms = (|| {
                let start = t.started_at.as_ref()?.0;
                let finish = t.finished_at.as_ref()?.0;
                // A missing time may be represented as a sentinel rather than null. The two
                // timestamps come from the same container/runtime, never from two hosts.
                if start.as_second() <= 0 || finish < start {
                    return None;
                }
                u64::try_from(finish.duration_since(start).as_millis()).ok()
            })();
            Outcome {
                exit_code: if signal.is_some() {
                    None
                } else {
                    Some(t.exit_code)
                },
                signal,
                out_of_memory: oom.then_some(0),
                runtime_error_exit,
                timed_out: deadline,
                wall_ms,
                container_wall_ms,
                log_incomplete: true,
                log_transport_interrupted: !log_eof,
                ..Default::default()
            }
        }
        None => Outcome {
            timed_out: deadline,
            wall_ms,
            log_incomplete: true,
            log_transport_interrupted: !log_eof,
            sandbox_error: if deadline {
                None
            } else {
                Some("the pod ended without a container status".into())
            },
            ..Default::default()
        },
    }
}

fn gone(e: &kube::Error) -> bool {
    matches!(e, kube::Error::Api(s) if s.code == 404)
}

#[async_trait]
impl Cluster for KubeCluster {
    fn verifier_denied(&self) -> bool {
        self.verifier_pin.ever_denied()
    }

    fn verifier_paused(&self) -> bool {
        self.verifier_pin.paused(Instant::now())
    }

    async fn create_volume(&self, pvc: &PersistentVolumeClaim) -> anyhow::Result<()> {
        match self.claims.create(&PostParams::default(), pvc).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(s)) if s.code == 409 => Ok(()),
            Err(e) => Err(refused(e, "the run's volume")),
        }
    }

    async fn delete_volume(&self, name: &str) -> anyhow::Result<()> {
        match self.claims.delete(name, &DeleteParams::default()).await {
            Ok(_) => Ok(()),
            Err(e) if gone(&e) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    async fn run_job(
        &self,
        job: &Job,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        let name = job
            .metadata
            .name
            .clone()
            .ok_or_else(|| anyhow::anyhow!("a Job needs a name"))?;
        let created = self
            .jobs
            .create(&PostParams::default(), job)
            .await
            .map_err(|e| refused(e, "the step's Job"))?;
        if super::strict_dependency::selected(job) {
            let result = self
                .wait_strict(job, &created, wait, log, fast_terminal_poll)
                .await;
            // Do not delete a replacement Job by name after an ambiguous readback. An exact
            // UID precondition is available from the server receipt; otherwise TTL/reaper own it.
            if created.metadata.name.as_ref() == Some(&name)
                && created.metadata.namespace == job.metadata.namespace
                && let Some(uid) = created.metadata.uid.as_ref().filter(|uid| !uid.is_empty())
            {
                let dp = DeleteParams {
                    propagation_policy: Some(PropagationPolicy::Background),
                    preconditions: Some(kube::api::Preconditions {
                        uid: Some(uid.clone()),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                if let Err(e) = self.jobs.delete(&name, &dp).await
                    && !gone(&e)
                {
                    tracing::warn!("could not delete an exact strict dependency Job");
                }
            }
            return result;
        }
        let out = self
            .wait_owned(
                &name,
                wait,
                log,
                Some((job, &created)),
                fast_terminal_poll,
                None,
            )
            .await;
        // Read before the Job goes: its pod goes with it. Not knowing the node costs a later step
        // a move of the volume, nothing more.
        let node = match self.the_pod(&name).await {
            Ok(pod) => pod.and_then(|p| p.spec).and_then(|s| s.node_name),
            Err(e) => {
                tracing::debug!(job = %name, error = %e, "could not read the node of a Job's pod");
                None
            }
        };
        // A Job that cannot be deleted now expires by its TTL, and the reaper removes it too.
        if let Err(e) = self.delete_job(&name).await {
            tracing::warn!(job = %name, error = %e, "could not delete a finished Job");
        }
        let (outcome, ended) = out?;
        Ok(Ran {
            outcome,
            node,
            ended,
        })
    }

    async fn run_kept_job(
        &self,
        job: &Job,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        // A strict dependency readback deletes its Job by UID; it is never adopted.
        if super::strict_dependency::selected(job) {
            return self.run_job(job, wait, log, fast_terminal_poll).await;
        }
        let name = job
            .metadata
            .name
            .clone()
            .ok_or_else(|| anyhow::anyhow!("a Job needs a name"))?;
        let created = self
            .jobs
            .create(&PostParams::default(), job)
            .await
            .map_err(|e| refused(e, "the step's Job"))?;
        let out = self
            .wait_owned(
                &name,
                wait,
                log,
                Some((job, &created)),
                fast_terminal_poll,
                None,
            )
            .await;
        let node = self
            .node_of(&name, created.metadata.uid.as_deref())
            .await
            .unwrap_or_else(|e| {
                tracing::debug!(job = %name, error = %e, "could not read the node of a Job's pod");
                None
            });
        let (outcome, ended) = out?;
        Ok(Ran {
            outcome,
            node,
            ended,
        })
    }

    async fn follow_job(
        &self,
        name: &str,
        uid: &str,
        wait: Duration,
        log: &Sender<Vec<u8>>,
        fast_terminal_poll: bool,
    ) -> anyhow::Result<Ran> {
        let job = self.jobs.get(name).await?;
        anyhow::ensure!(
            job.metadata.uid.as_deref() == Some(uid),
            "the Job {name} is another Job than the one adopted"
        );
        let out = self
            .wait_owned(name, wait, log, None, fast_terminal_poll, Some(uid))
            .await;
        let node = self.node_of(name, Some(uid)).await.unwrap_or_else(|e| {
            tracing::debug!(job = %name, error = %e, "could not read the node of a Job's pod");
            None
        });
        let (outcome, ended) = out?;
        Ok(Ran {
            outcome,
            node,
            ended,
        })
    }

    async fn jobs_of_run(&self, run: &str) -> anyhow::Result<Vec<KeptJob>> {
        let lp = ListParams::default().labels(&format!("qed.so/run={run}"));
        let mut out = Vec::new();
        for j in self.jobs.list(&lp).await?.items {
            let name = j.metadata.name.clone().unwrap_or_default();
            let uid = j.metadata.uid.clone().unwrap_or_default();
            // A pod that only carries the Job's name as a label is not its pod.
            let pod = if uid.is_empty() {
                None
            } else {
                self.the_pod_of(&name, Some(&uid)).await?
            };
            let phase = pod
                .as_ref()
                .and_then(|p| p.status.as_ref())
                .and_then(|s| s.phase.clone())
                .unwrap_or_default();
            out.push(KeptJob {
                spec: serde_json::to_value(&j.spec)?,
                annotations: j.metadata.annotations.clone().unwrap_or_default(),
                node: pod.and_then(|p| p.spec).and_then(|s| s.node_name),
                ended: phase == "Succeeded" || phase == "Failed",
                name,
                uid,
            });
        }
        Ok(out)
    }

    async fn remove_job(&self, name: &str, uid: &str) -> anyhow::Result<()> {
        let dp = DeleteParams {
            propagation_policy: Some(PropagationPolicy::Foreground),
            preconditions: Some(kube::api::Preconditions {
                uid: Some(uid.into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        match self.jobs.delete(name, &dp).await {
            Ok(_) => {}
            // Gone, or the Job of that name is another, made since: its UID fails the
            // precondition.
            Err(e) if gone(&e) || matches!(&e, kube::Error::Api(s) if s.code == 409) => {}
            Err(e) => return Err(e.into()),
        }
        // A pod deleted with its Job may run until its grace period ends.
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let job_left = match self.jobs.get(name).await {
                Ok(j) => j.metadata.uid.as_deref() == Some(uid),
                Err(e) if gone(&e) => false,
                Err(e) => return Err(e.into()),
            };
            if !job_left && self.the_pod_of(name, Some(uid)).await?.is_none() {
                return Ok(());
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "the Job {name} and its pod were not gone 3 minutes after their deletion"
            );
            tokio::time::sleep(self.patience.poll).await;
        }
    }

    async fn job_ended(&self, name: &str, uid: &str) -> anyhow::Result<bool> {
        Ok(match self.the_pod_of(name, Some(uid)).await? {
            None => true,
            Some(p) => {
                let phase = p.status.and_then(|s| s.phase).unwrap_or_default();
                phase == "Succeeded" || phase == "Failed"
            }
        })
    }

    async fn node_of(&self, job: &str, uid: Option<&str>) -> anyhow::Result<Option<String>> {
        Ok(self
            .owned_pod(job, uid)
            .await?
            .and_then(|p| p.spec)
            .and_then(|s| s.node_name))
    }

    async fn delete_job(&self, name: &str) -> anyhow::Result<()> {
        let dp = DeleteParams {
            propagation_policy: Some(PropagationPolicy::Background),
            ..Default::default()
        };
        match self.jobs.delete(name, &dp).await {
            Ok(_) => Ok(()),
            Err(e) if gone(&e) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    async fn placement_pods(&self) -> anyhow::Result<Option<Vec<Pod>>> {
        let page = self.pods.list(&ListParams::default().limit(128)).await?;
        Ok(
            if page
                .metadata
                .continue_
                .as_deref()
                .is_some_and(|c| !c.is_empty())
            {
                None
            } else {
                Some(page.items)
            },
        )
    }

    async fn labelled(&self) -> anyhow::Result<Vec<Labelled>> {
        let lp = ListParams::default().labels("qed.so/run");
        let run = |m: &k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta| {
            m.labels
                .as_ref()
                .and_then(|l| l.get("qed.so/run").cloned())
                .unwrap_or_default()
        };
        let mut out = Vec::new();
        for j in self.jobs.list(&lp).await?.items {
            out.push(Labelled {
                job: true,
                name: j.metadata.name.clone().unwrap_or_default(),
                run: run(&j.metadata),
            });
        }
        for c in self.claims.list(&lp).await?.items {
            out.push(Labelled {
                job: false,
                name: c.metadata.name.clone().unwrap_or_default(),
                run: run(&c.metadata),
            });
        }
        Ok(out)
    }

    async fn quotas(&self) -> anyhow::Result<Vec<Quota>> {
        let quotas = self.quotas.list(&ListParams::default()).await?;
        Ok(quotas.items.iter().filter_map(quota_of).collect())
    }

    async fn run_pods(&self) -> anyhow::Result<Vec<RunPod>> {
        let lp = ListParams::default().labels("qed.so/run");
        Ok(self
            .pods
            .list(&lp)
            .await?
            .items
            .iter()
            .filter_map(run_pod)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What the pod listings after the wait answer.
    #[derive(Clone, Copy)]
    enum Later {
        Pod,
        Empty,
        Error,
    }

    /// `run_job` against an API server whose Job ran on `node`, with later pod listings as `later`.
    async fn node_of_run(node: Option<&'static str>, later: Later) -> Option<String> {
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        use axum::{Json, Router, routing::get};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };

        let pod = move || {
            let mut p = json!({
                "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "step-pod"},
                "spec": {"containers": [{"name": "step"}]},
                "status": {"phase": "Succeeded", "containerStatuses": [{
                    "name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "",
                    "state": {"terminated": {"exitCode": 0}}
                }]}
            });
            if let Some(n) = node {
                p["spec"]["nodeName"] = json!(n);
            }
            p
        };
        let job = || {
            json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": "step"},
                   "status": {}})
        };
        let listings = Arc::new(AtomicUsize::new(0));
        // Deleting the Job takes its pod with it: later listings find nothing.
        let deleted = Arc::new(AtomicBool::new(false));
        let deleting = Arc::clone(&deleted);
        let api = Router::new()
            .route(
                "/apis/batch/v1/namespaces/test/jobs",
                axum::routing::post(move || async move { Json(job()) }),
            )
            .route(
                "/apis/batch/v1/namespaces/test/jobs/step",
                get(move || async move { Json(job()) }).delete(move || {
                    deleting.store(true, Ordering::SeqCst);
                    async move { Json(job()) }
                }),
            )
            .route(
                "/api/v1/namespaces/test/pods",
                get(move || {
                    let first = listings.fetch_add(1, Ordering::SeqCst) == 0;
                    let gone = deleted.load(Ordering::SeqCst);
                    async move {
                        let list = |items: Vec<serde_json::Value>| {
                            Json(
                                json!({"apiVersion": "v1", "kind": "PodList", "metadata": {},
                                        "items": items}),
                            )
                            .into_response()
                        };
                        match (first, later) {
                            _ if gone => list(vec![]),
                            (true, _) | (false, Later::Pod) => list(vec![pod()]),
                            (false, Later::Empty) => list(vec![]),
                            (false, Later::Error) => {
                                StatusCode::INTERNAL_SERVER_ERROR.into_response()
                            }
                        }
                    }
                }),
            )
            .route(
                "/api/v1/namespaces/test/pods/step-pod",
                get(move || async move { Json(pod()) }),
            )
            .route(
                "/api/v1/namespaces/test/pods/step-pod/log",
                get(|| async { "" }),
            );
        let cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
        let job: Job = serde_json::from_value(job()).unwrap();
        let (log, _messages) = tokio::sync::mpsc::channel(8);
        let ran = cluster
            .run_job(&job, Duration::from_secs(5), &log, false)
            .await
            .unwrap();
        assert_eq!(ran.outcome.exit_code, Some(0));
        ran.node
    }

    /// The executor sends a run's next Job to the node its volume is on, so the node must come from
    /// the pod while the Job, and with it the pod, still exists.
    #[tokio::test]
    async fn the_node_of_a_jobs_pod_comes_from_the_pod_before_the_job_goes() {
        assert_eq!(
            node_of_run(Some("node-7"), Later::Pod).await.as_deref(),
            Some("node-7")
        );
        assert_eq!(node_of_run(None, Later::Pod).await, None);
        assert_eq!(node_of_run(Some("node-7"), Later::Empty).await, None);
        assert_eq!(node_of_run(Some("node-7"), Later::Error).await, None);
    }

    #[tokio::test]
    async fn only_selected_clean_log_eof_accelerates_terminal_status_reads() {
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        use axum::{Json, Router, routing::get};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        async fn observed(fast: bool, clean_log: bool) -> (u64, usize) {
            let reads = Arc::new(AtomicUsize::new(0));
            let read_pods = reads.clone();
            let api = Router::new()
                .route(
                    "/apis/batch/v1/namespaces/test/jobs/step",
                    get(|| async {
                        Json(json!({
                            "apiVersion":"batch/v1", "kind":"Job",
                            "metadata":{"name":"step"}, "status":{}
                        }))
                    }),
                )
                .route(
                    "/api/v1/namespaces/test/pods",
                    get(|| async {
                        Json(json!({
                            "apiVersion":"v1", "kind":"PodList", "metadata":{},
                            "items":[{"metadata":{"name":"step-pod"},"status":{"phase":"Running"}}]
                        }))
                    }),
                )
                .route(
                    "/api/v1/namespaces/test/pods/step-pod/log",
                    get(move || async move {
                        if clean_log {
                            "ordinary diagnostic\n".into_response()
                        } else {
                            (StatusCode::INTERNAL_SERVER_ERROR, "log unavailable").into_response()
                        }
                    }),
                )
                .route(
                    "/api/v1/namespaces/test/pods/step-pod",
                    get(move || {
                        let terminal = read_pods.fetch_add(1, Ordering::SeqCst) != 0;
                        async move {
                            Json(if terminal {
                                json!({
                                    "metadata":{"name":"step-pod"},
                                    "status":{"phase":"Failed", "containerStatuses":[{
                                        "name":"step", "ready":false, "restartCount":0, "image":"i",
                                        "imageID":"", "state":{"terminated":{"exitCode":7}}
                                    }]}
                                })
                            } else {
                                json!({"metadata":{"name":"step-pod"},"status":{"phase":"Running"}})
                            })
                        }
                    }),
                );
            let cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
            let (log, mut messages) = tokio::sync::mpsc::channel(8);
            let outcome = cluster
                .wait("step", Duration::from_secs(10), &log, None, fast)
                .await
                .unwrap();
            assert_eq!(outcome.exit_code, Some(7));
            assert!(!outcome.timed_out);
            assert_eq!(outcome.log_transport_interrupted, !clean_log);
            if clean_log {
                let mut captured = Vec::new();
                while let Ok(chunk) = messages.try_recv() {
                    captured.extend(chunk);
                }
                assert_eq!(captured, b"ordinary diagnostic\n");
            }
            (
                outcome
                    .kubernetes_pod_timing
                    .unwrap()
                    .terminal_status_poll_elapsed_ms
                    .unwrap(),
                reads.load(Ordering::SeqCst),
            )
        }

        let (fast, default, broken) = tokio::join!(
            observed(true, true),
            observed(false, true),
            observed(true, false),
        );
        assert_eq!((fast.1, default.1, broken.1), (2, 2, 2));
        assert!(
            fast.0 >= 200 && fast.0 < default.0,
            "{fast:?} vs {default:?}"
        );
        assert!(default.0 >= 1800, "{default:?}");
        assert!(broken.0 >= 1800, "{broken:?}");
    }

    #[tokio::test]
    async fn a_finished_pod_supplies_its_exit_even_when_the_job_failed() {
        use axum::{Json, Router, routing::get};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        fn finished_pod() -> serde_json::Value {
            json!({
                "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "step", "creationTimestamp": "2026-01-02T03:04:01Z"},
                "status": {
                    "phase": "Failed", "startTime": "2026-01-02T03:04:04Z",
                    "conditions": [{"type": "PodScheduled", "status": "True", "lastTransitionTime": "2026-01-02T03:04:03Z"}],
                    "containerStatuses": [{
                    "name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "",
                    "state": {"terminated": {"exitCode": 1, "startedAt": "2026-01-02T03:04:09Z", "finishedAt": "2026-01-02T03:04:15Z"}}
                }]}
            })
        }

        let diagnostic = "error: Lean default exited with 1\n";
        let failed_pod = Arc::new(AtomicBool::new(false));
        let failed_job = Arc::clone(&failed_pod);
        let api = Router::new()
            .route(
                "/apis/batch/v1/namespaces/test/jobs/step",
                get(move || {
                    failed_job.store(true, Ordering::SeqCst);
                    async {
                        Json(json!({
                            "apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": "step", "creationTimestamp": "2026-01-02T03:04:00Z"},
                            "status": {"conditions": [{
                                "type": "Failed", "status": "True", "reason": "BackoffLimitExceeded"
                            }]}
                        }))
                    }
                }),
            )
            .route(
                "/api/v1/namespaces/test/pods",
                get(move || {
                    let mut pod = finished_pod();
                    if !failed_pod.load(Ordering::SeqCst) {
                        pod["status"] = json!({"phase": "Pending"});
                    }
                    async move {
                        Json(json!({
                            "apiVersion": "v1", "kind": "PodList", "metadata": {},
                            "items": [pod]
                        }))
                    }
                }),
            )
            .route(
                "/api/v1/namespaces/test/pods/step",
                get(|| async { Json(finished_pod()) }),
            )
            .route(
                "/api/v1/namespaces/test/pods/step/log",
                get(move || async move { diagnostic }),
            );
        let cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
        let (log, mut messages) = tokio::sync::mpsc::channel(2);
        let outcome = cluster
            .wait("step", Duration::from_secs(3), &log, None, false)
            .await
            .unwrap();
        assert_eq!(outcome.exit_code, Some(1));
        assert!(outcome.sandbox_error.is_none());
        assert!(outcome.log_incomplete);
        assert!(!outcome.log_transport_interrupted);
        assert_eq!(messages.try_recv().unwrap(), diagnostic.as_bytes());
        assert_eq!(outcome.container_wall_ms, Some(6000));
        let timing = outcome.kubernetes_pod_timing.unwrap();
        assert_eq!(timing.job_created_to_pod_created_ms, Some(1000));
        assert_eq!(timing.pod_created_to_scheduled_ms, Some(2000));
        assert_eq!(timing.pod_scheduled_to_start_ms, Some(1000));
        assert_eq!(timing.pod_start_to_container_start_ms, Some(5000));
        assert_eq!(timing.container_finish_to_job_completion_ms, None);
        assert!(
            timing.api_wait_until_non_pending_ms.unwrap()
                + timing.log_follow_elapsed_ms.unwrap()
                + timing.terminal_status_poll_elapsed_ms.unwrap()
                <= outcome.wall_ms
        );
    }

    #[test]
    fn a_pod_that_waits_says_what_holds_it() {
        let pod: Pod = serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "p"},
            "status": {"phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/5 nodes are available: 5 node(s) had untolerated taint."
            }]}
        }))
        .unwrap();
        let events: Vec<Event> = serde_json::from_value(json!([
            {"metadata": {"name": "a"}, "involvedObject": {}, "type": "Warning",
             "reason": "FailedScheduling", "message": "old", "lastTimestamp": "2026-12-06T18:00:00Z"},
            {"metadata": {"name": "b"}, "involvedObject": {}, "type": "Normal",
             "reason": "TriggeredScaleUp", "message": "pod triggered scale-up",
             "lastTimestamp": "2026-12-06T18:20:00Z"},
            {"metadata": {"name": "c"}, "involvedObject": {}, "type": "Warning",
             "reason": "NotTriggerScaleUp", "message": "pod didn't trigger scale-up: max node group size reached",
             "lastTimestamp": "2026-12-06T18:10:00Z"}
        ]))
        .unwrap();
        let why = held_by(&pod, &events);
        assert!(
            why.starts_with("not scheduled (Unschedulable): 0/5 nodes"),
            "{why}"
        );
        assert!(
            why.ends_with(
                "NotTriggerScaleUp: pod didn't trigger scale-up: max node group size reached"
            ),
            "{why}"
        );

        let pulling: Pod = serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "p"},
            "status": {"phase": "Pending", "containerStatuses": [{
                "name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "",
                "state": {"waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image"}}
            }]}
        }))
        .unwrap();
        assert_eq!(
            held_by(&pulling, &[]),
            "container ImagePullBackOff: Back-off pulling image"
        );
        let quiet: Pod = serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "p"}, "status": {"phase": "Pending"}
        }))
        .unwrap();
        assert_eq!(
            held_by(&quiet, &[]),
            "the pod stayed Pending and the cluster gave no reason"
        );
        let long = "x".repeat(2000);
        let noisy: Vec<Event> = serde_json::from_value(json!([
            {"metadata": {"name": "a"}, "involvedObject": {}, "type": "Warning", "reason": "R", "message": long}
        ]))
        .unwrap();
        assert!(held_by(&pod, &noisy).chars().count() <= 601);
    }

    #[tokio::test]
    async fn a_job_without_a_pod_says_what_the_cluster_said() {
        use axum::{Json, Router, http::StatusCode, routing::get};
        let api = Router::new()
            .route(
                "/apis/batch/v1/namespaces/test/jobs/step",
                get(|| async {
                    Json(json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": "step"},
                        "spec": {"template": {}, "suspend": false},
                        "status": {"conditions": [{"type": "FailureTarget", "status": "False"}]}}))
                }),
            )
            .route(
                "/api/v1/namespaces/test/pods",
                get(|| async {
                    Json(json!({"apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": []}))
                }),
            )
            .route(
                "/api/v1/namespaces/test/events",
                get(|| async {
                    Json(json!({"apiVersion": "v1", "kind": "EventList", "metadata": {}, "items": [
                        {"metadata": {"name": "a"}, "involvedObject": {}, "type": "Warning", "reason": "FailedCreate",
                         "message": "Error creating: pods \"step-x\" is forbidden: exceeded quota: qed-verify",
                         "lastTimestamp": "2026-12-06T22:10:00Z"},
                        {"metadata": {"name": "b"}, "involvedObject": {}, "type": "Normal", "reason": "Old",
                         "message": "older", "lastTimestamp": "2026-12-06T22:00:00Z"}
                    ]}))
                }),
            );
        let cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
        let why = cluster.not_started("step", None).await;
        assert!(
            why.starts_with("no pod was created; the Job has 0 active, 0 succeeded, 0 failed pods; its events: FailedCreate: Error creating: pods \"step-x\" is forbidden: exceeded quota"),
            "{why}"
        );
        assert!(why.ends_with("| Old: older"), "{why}");

        // Without the right to read events, the page says that instead of nothing.
        let api = Router::new()
            .route(
                "/apis/batch/v1/namespaces/test/jobs/step",
                get(|| async {
                    Json(json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": "step"},
                        "spec": {"template": {}, "suspend": true}, "status": {"active": 0}}))
                }),
            )
            .route(
                "/api/v1/namespaces/test/pods",
                get(|| async {
                    Json(json!({"apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": []}))
                }),
            )
            .route(
                "/api/v1/namespaces/test/events",
                get(|| async {
                    (
                        StatusCode::FORBIDDEN,
                        Json(json!({"apiVersion": "v1", "kind": "Status", "status": "Failure",
                            "message": "events is forbidden", "reason": "Forbidden", "code": 403})),
                    )
                }),
            );
        let cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
        let why = cluster.not_started("step", None).await;
        assert!(why.contains("and is suspended"), "{why}");
        assert!(why.contains("its events could not be read:"), "{why}");
    }

    #[tokio::test]
    async fn a_pod_the_deadline_removed_is_still_described() {
        use axum::{Json, Router, routing::get};
        // The Job's deadline has deleted the pod; its events remain.
        let api = Router::new()
            .route(
                "/api/v1/namespaces/test/pods",
                get(|| async {
                    Json(json!({"apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": []}))
                }),
            )
            .route(
                "/api/v1/namespaces/test/events",
                get(|| async {
                    Json(json!({"apiVersion": "v1", "kind": "EventList", "metadata": {}, "items": [
                        {"metadata": {"name": "e"}, "involvedObject": {}, "type": "Warning", "reason": "FailedScheduling",
                         "message": "0/3 nodes are available: 3 node(s) didn't match Pod's node affinity/selector"}
                    ]}))
                }),
            );
        let cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
        let seen: Pod = serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "step-x"},
            "status": {"phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/3 nodes are available"
            }]}
        }))
        .unwrap();
        let why = cluster.not_started("step", Some(&seen)).await;
        assert!(
            why.starts_with("not scheduled (Unschedulable): 0/3 nodes are available"),
            "{why}"
        );
        assert!(why.contains("FailedScheduling: 0/3 nodes"), "{why}");
    }

    #[tokio::test]
    async fn a_step_whose_pod_never_starts_is_a_fault_that_says_why() {
        use axum::{Json, Router, routing::get};
        let api = Router::new()
            .route(
                "/apis/batch/v1/namespaces/test/jobs/step",
                get(|| async {
                    Json(json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": "step"}, "status": {}}))
                }),
            )
            .route(
                "/api/v1/namespaces/test/pods",
                get(|| async {
                    Json(json!({"apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": [{
                        "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "step-x"},
                        "status": {"phase": "Pending", "conditions": [{
                            "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                            "message": "0/3 nodes are available"
                        }]}
                    }]}))
                }),
            )
            .route(
                "/api/v1/namespaces/test/events",
                get(|| async {
                    Json(json!({"apiVersion": "v1", "kind": "EventList", "metadata": {}, "items": [
                        {"metadata": {"name": "e"}, "involvedObject": {}, "type": "Warning",
                         "reason": "FailedScheduling", "message": "0/3 nodes are available"}
                    ]}))
                }),
            );
        let cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
        let (log, _messages) = tokio::sync::mpsc::channel(2);
        let outcome = cluster
            .wait("step", Duration::from_secs(1), &log, None, false)
            .await
            .unwrap();
        assert!(!outcome.timed_out);
        let why = outcome.sandbox_error.expect("a fault");
        assert!(
            why.starts_with("its pod did not start within 1 minute: not scheduled (Unschedulable)"),
            "{why}"
        );
        assert!(why.contains("FailedScheduling"), "{why}");
    }

    #[tokio::test]
    async fn pod_logs_deliver_bounded_chunks_without_changing_bytes() {
        let mut input = "Lean · ready\r\n".as_bytes().to_vec();
        input.extend(vec![b'a'; 2 * POD_LOG_CHUNK_BYTES]);
        input.extend_from_slice(b"\xff\nlast diagnostic");
        let (log, mut messages) = tokio::sync::mpsc::channel(2);
        let bytes = input.as_slice();
        let send = async move { follow_pod_logs(futures::io::Cursor::new(bytes), &log).await };
        let receive = async {
            let mut reconstructed = Vec::new();
            while let Some(chunk) = messages.recv().await {
                assert!(!chunk.is_empty());
                assert!(chunk.len() <= POD_LOG_CHUNK_BYTES);
                reconstructed.extend(chunk);
            }
            reconstructed
        };

        let (eof, reconstructed) = tokio::join!(send, receive);
        assert!(eof);
        assert_eq!(reconstructed, input);
    }

    #[tokio::test]
    async fn a_broken_pod_log_stream_keeps_the_captured_bytes() {
        use futures::TryStreamExt;

        let stream = futures::stream::iter([
            Ok(&b"first chunk"[..]),
            Err(std::io::Error::other("a dropped connection")),
        ])
        .into_async_read();
        let (log, mut messages) = tokio::sync::mpsc::channel(2);
        assert!(!follow_pod_logs(stream, &log).await);
        assert_eq!(messages.recv().await.as_deref(), Some(&b"first chunk"[..]));
    }

    #[test]
    fn container_duration_comes_from_ordered_runtime_timestamps_only() {
        let pod = |start, finish| {
            serde_json::from_value::<Pod>(json!({"status": {"phase": "Succeeded", "containerStatuses": [
                {"name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "",
                 "state": {"terminated": {"exitCode": 0, "startedAt": start, "finishedAt": finish}}}]}}))
            .unwrap()
        };
        let timed = pod(Some("2026-01-02T03:04:05Z"), Some("2026-01-02T03:04:07Z"));
        let outcome = outcome_of(&timed, 9876, true);
        assert_eq!(outcome.wall_ms, 9876);
        assert_eq!(outcome.container_wall_ms, Some(2000));
        for (start, finish) in [
            (None, Some("2026-01-02T03:04:07Z")),
            (Some("2026-01-02T03:04:05Z"), None),
            (Some("2026-01-02T03:04:07Z"), Some("2026-01-02T03:04:05Z")),
            (Some("0001-01-01T00:00:00Z"), Some("2026-01-02T03:04:07Z")),
        ] {
            assert_eq!(
                outcome_of(&pod(start, finish), 9876, true).container_wall_ms,
                None
            );
        }
    }

    #[test]
    fn exit_codes_signals_and_deadlines_come_from_the_status() {
        let pod: Pod = serde_json::from_value(json!({"status": {"phase": "Failed", "containerStatuses": [
            {"name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "", "state": {"terminated": {"exitCode": 1}}}]}}))
        .unwrap();
        let outcome = outcome_of(&pod, 5, true);
        assert_eq!(outcome.exit_code, Some(1));
        assert!(outcome.log_incomplete);
        assert!(!outcome.log_transport_interrupted);
        assert!(outcome_of(&pod, 5, false).log_transport_interrupted);
        let oom: Pod = serde_json::from_value(json!({"status": {"phase": "Failed", "containerStatuses": [
            {"name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "", "state": {"terminated": {"exitCode": 137, "reason": "OOMKilled"}}}]}}))
        .unwrap();
        let o = outcome_of(&oom, 5, true);
        assert_eq!((o.exit_code, o.signal), (None, Some(9)));
        let late: Pod = serde_json::from_value(
            json!({"status": {"phase": "Failed", "reason": "DeadlineExceeded"}}),
        )
        .unwrap();
        assert!(outcome_of(&late, 5, false).timed_out);
        assert!(!o.runtime_error_exit);
        let bad: Pod = serde_json::from_value(json!({"status": {"phase": "Pending", "containerStatuses": [
            {"name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "", "state": {"waiting": {"reason": "CreateContainerConfigError", "message": "no such path"}}}]}}))
        .unwrap();
        assert!(start_failure(&bad).unwrap().contains("no such path"));
        let pulling: Pod = serde_json::from_value(json!({"status": {"phase": "Pending", "containerStatuses": [
            {"name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "", "state": {"waiting": {"reason": "ContainerCreating"}}}]}}))
        .unwrap();
        assert_eq!(start_failure(&pulling), None);
    }

    /// runsc 20261012.0 under the systemd cgroup driver reports a memory kill as exit code 128
    /// with containerd's generic reason, `Error` (google/gvisor#14905). Only such an end may be
    /// one, and it stays exit code 128.
    #[test]
    fn exit_128_with_no_reason_but_error_may_be_a_memory_kill() {
        let ended = |terminated: serde_json::Value| {
            let pod: Pod =
                serde_json::from_value(json!({"status": {"phase": "Failed", "containerStatuses": [
                {"name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "",
                 "state": {"terminated": terminated}}]}}))
                .unwrap();
            outcome_of(&pod, 5, true)
        };
        for t in [
            json!({"exitCode": 128}),
            json!({"exitCode": 128, "reason": "Error"}),
        ] {
            let o = ended(t.clone());
            assert!(o.runtime_error_exit && o.may_be_out_of_memory(), "{t}");
            assert_eq!(
                (o.exit_code, o.signal, o.out_of_memory),
                (Some(128), None, None),
                "{t}"
            );
        }
        for t in [
            json!({"exitCode": 128, "reason": "StartError"}),
            json!({"exitCode": 128, "signal": 9}),
            json!({"exitCode": 128, "reason": "ContainerCannotRun"}),
            json!({"exitCode": 137, "reason": "Error"}),
            json!({"exitCode": 1, "reason": "Error"}),
            json!({"exitCode": 0, "reason": "Completed"}),
        ] {
            let o = ended(t.clone());
            assert!(!o.runtime_error_exit && !o.may_be_out_of_memory(), "{t}");
        }
        let oom = ended(json!({"exitCode": 137, "reason": "OOMKilled"}));
        assert!(!oom.runtime_error_exit && oom.may_be_out_of_memory());
    }

    fn quick(api: axum::Router, placement: Duration) -> KubeCluster {
        let mut cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
        cluster.patience = Patience {
            create: Duration::ZERO,
            placement,
            poll: Duration::from_millis(20),
        };
        cluster
    }

    fn forbidden(message: &str) -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
        (
            axum::http::StatusCode::FORBIDDEN,
            axum::Json(json!({"apiVersion": "v1", "kind": "Status", "metadata": {},
                "status": "Failure", "message": message, "reason": "Forbidden", "code": 403})),
        )
    }

    const CLAIM_QUOTA: &str = "persistentvolumeclaims \"qed-run-1\" is forbidden: exceeded quota: \
        qed-verify, requested: persistentvolumeclaims=1, used: persistentvolumeclaims=8, \
        limited: persistentvolumeclaims=8";

    /// The API server's 403 `exceeded quota` on a run's volume or a step's Job is no room, as on
    /// 7 Dec 2026; a 403 for any other reason (the admission policy) is not.
    #[tokio::test]
    async fn a_quota_refusal_is_no_room_and_other_refusals_are_not() {
        use axum::{Router, routing::post};
        let policy = "jobs.batch \"step\" is forbidden: ValidatingAdmissionPolicy \
            'qed-verify-sandboxed' denied request: Pods in qed-verify must use the gvisor-qed \
            runtime class.";
        let api = Router::new()
            .route(
                "/api/v1/namespaces/test/persistentvolumeclaims",
                post(|| async { forbidden(CLAIM_QUOTA) }),
            )
            .route(
                "/apis/batch/v1/namespaces/test/jobs",
                post(move || async move { forbidden(policy) }),
            );
        let cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
        let pvc: PersistentVolumeClaim = serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": {"name": "qed-run-1"}
        }))
        .unwrap();
        let e = cluster.create_volume(&pvc).await.unwrap_err();
        assert_eq!(crate::room::no_room(&e).unwrap().waited, Duration::ZERO);
        assert_eq!(
            crate::room::no_room(&e).map(|n| n.why.clone()),
            Some(format!(
                "the cluster refused the run's volume: {CLAIM_QUOTA}"
            ))
        );
        let job: Job = serde_json::from_value(json!({
            "apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": "step"}
        }))
        .unwrap();
        let (log, _) = tokio::sync::mpsc::channel(1);
        let e = cluster
            .run_job(&job, Duration::from_secs(5), &log, false)
            .await
            .unwrap_err();
        assert!(crate::room::no_room(&e).is_none(), "{e:#}");
        assert!(format!("{e:#}").contains("gvisor-qed"), "{e:#}");

        let quota = "jobs.batch \"step\" is forbidden: exceeded quota: qed-verify, requested: \
            count/jobs.batch=1, used: count/jobs.batch=32, limited: count/jobs.batch=32";
        let api = Router::new().route(
            "/apis/batch/v1/namespaces/test/jobs",
            post(move || async move { forbidden(quota) }),
        );
        let cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
        let e = cluster
            .run_job(&job, Duration::from_secs(5), &log, false)
            .await
            .unwrap_err();
        assert_eq!(
            crate::room::no_room(&e).map(|n| n.why.clone()),
            Some(format!("the cluster refused the step's Job: {quota}"))
        );
    }

    /// A Job whose pod the quota refuses waits, since the Job controller makes the pod once the
    /// quota has room, and the run goes back to the queue when the wait is longer than the
    /// startup margin. A pod refused by the admission policy is the step's fault at once.
    #[tokio::test]
    async fn a_pod_the_quota_refuses_waits_for_room() {
        use axum::{Json, Router, routing::get};
        let api = |message: &'static str| {
            Router::new()
                .route(
                    "/apis/batch/v1/namespaces/test/jobs/step",
                    get(|| async {
                        Json(json!({"apiVersion": "batch/v1", "kind": "Job",
                            "metadata": {"name": "step"}, "status": {}}))
                    }),
                )
                .route(
                    "/api/v1/namespaces/test/pods",
                    get(|| async {
                        Json(json!({"apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": []}))
                    }),
                )
                .route(
                    "/api/v1/namespaces/test/events",
                    get(move || async move {
                        Json(json!({"apiVersion": "v1", "kind": "EventList", "metadata": {}, "items": [
                            {"metadata": {"name": "e"}, "involvedObject": {}, "type": "Warning",
                             "reason": "FailedCreate", "message": message}]}))
                    }),
                )
        };
        let quota = "Error creating: pods \"step-x\" is forbidden: exceeded quota: qed-verify, \
            requested: requests.memory=10Gi, used: requests.memory=80Gi, limited: requests.memory=80Gi";
        let placement = Duration::from_millis(300);
        let (log, _) = tokio::sync::mpsc::channel(1);
        let started = Instant::now();
        let e = quick(api(quota), placement)
            .wait("step", Duration::from_secs(30), &log, None, false)
            .await
            .unwrap_err();
        assert!(started.elapsed() >= placement, "it waited for room");
        let refusal = crate::room::no_room(&e).expect("no room");
        assert!(refusal.waited >= placement);
        assert!(refusal.waited <= started.elapsed());
        let why = &refusal.why;
        assert!(
            why.starts_with("the cluster refused the step's pod for ") && why.ends_with(quota),
            "{why}"
        );
        assert!(!refusal.no_node, "a quota's refusal is a wait for room");

        let policy = "Error creating: pods \"step-x\" is forbidden: ValidatingAdmissionPolicy \
            'qed-verify-sandboxed' denied request: Pods in qed-verify must use the gvisor-qed \
            runtime class.";
        let outcome = quick(api(policy), Duration::from_secs(600))
            .wait("step", Duration::from_secs(30), &log, None, false)
            .await
            .unwrap();
        assert_eq!(
            outcome.sandbox_error,
            Some(format!("the cluster refused the step's pod: {policy}"))
        );
    }

    #[tokio::test]
    async fn only_confirmed_first_spread_refusal_waits_for_room_after_margin() {
        use axum::{Json, Router, routing::get};
        let settings = super::super::spec::test_settings(std::path::Path::new("/var/lib/qed"));
        let mut sent = super::super::spec::collect_job(
            &settings,
            "step",
            "a",
            "qed-run-a",
            "https://example.test",
            "sha",
        )
        .unwrap();
        super::super::first_spread::apply(&mut sent, "a", true).unwrap();
        let mut created = sent.clone();
        created.metadata.uid = Some("exact-job-uid".into());
        let template = serde_json::to_value(&created.spec.as_ref().unwrap().template).unwrap();
        let message = "0/2 nodes are available: 2 node(s) didn't match pod anti-affinity rules.";
        let pod = |owner: &str, why: &str| {
            let mut meta = template["metadata"].clone();
            meta["name"] = json!("step-pod");
            meta["ownerReferences"] = json!([{
                "apiVersion":"batch/v1","kind":"Job","name":"step","uid":owner,"controller":true
            }]);
            json!({
                "apiVersion":"v1","kind":"Pod","metadata":meta,
                "spec":template["spec"],
                "status":{"phase":"Pending","conditions":[{"type":"PodScheduled","status":"False",
                    "reason":"Unschedulable","message":why}]}
            })
        };
        let api = |pod: serde_json::Value| {
            Router::new()
                .route("/apis/batch/v1/namespaces/test/jobs/step", get(|| async {
                    Json(json!({"apiVersion":"batch/v1","kind":"Job","metadata":{"name":"step"},"status":{}}))
                }))
                .route("/api/v1/namespaces/test/pods", get(move || {
                    let pod = pod.clone();
                    async move { Json(json!({"apiVersion":"v1","kind":"PodList","metadata":{},"items":[pod]})) }
                }))
                .route("/api/v1/namespaces/test/events", get(|| async {
                    Json(json!({"apiVersion":"v1","kind":"EventList","metadata":{},"items":[]}))
                }))
        };
        let (log, _rx) = tokio::sync::mpsc::channel(1);
        let margin = Duration::from_millis(100);
        let started = Instant::now();
        let error = quick(api(pod("exact-job-uid", message)), margin)
            .wait(
                "step",
                Duration::from_secs(2),
                &log,
                Some((&sent, &created)),
                false,
            )
            .await
            .unwrap_err();
        assert!(crate::room::no_room(&error).unwrap().waited >= margin);
        assert!(started.elapsed() >= margin);
        let wrong_owner = pod("other-job", message);
        let wrong_reason = pod(
            "exact-job-uid",
            "0/2 nodes are available: 2 node(s) didn't match Pod's node affinity/selector.",
        );
        let existing_only = pod(
            "exact-job-uid",
            "0/2 nodes are available: 2 node(s) didn't satisfy existing pods anti-affinity rules.",
        );
        let mut wrong_term = pod("exact-job-uid", message);
        wrong_term["spec"]["affinity"]["podAntiAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]
            [0]["topologyKey"] = json!("topology.kubernetes.io/zone");
        for pod in [wrong_owner, wrong_reason, existing_only, wrong_term] {
            let outcome = quick(api(pod), margin)
                .wait(
                    "step",
                    Duration::from_millis(250),
                    &log,
                    Some((&sent, &created)),
                    false,
                )
                .await
                .unwrap();
            assert!(outcome.sandbox_error.unwrap().contains("did not start"));
        }
        let unselected = super::super::spec::collect_job(
            &settings,
            "step",
            "a",
            "qed-run-a",
            "https://example.test",
            "sha",
        )
        .unwrap();
        let outcome = quick(api(pod("exact-job-uid", message)), margin)
            .wait(
                "step",
                Duration::from_millis(250),
                &log,
                Some((&unselected, &created)),
                false,
            )
            .await
            .unwrap();
        assert!(outcome.sandbox_error.unwrap().contains("did not start"));
    }

    /// A pod that no node has room for waits for the autoscaler, and its run goes back to the
    /// queue past the startup margin. A pod no node may take (a taint) is not waiting for room.
    #[tokio::test]
    async fn a_pod_no_node_has_room_for_waits_for_room() {
        use axum::{Json, Router, routing::get};
        let api = |message: &'static str| {
            Router::new()
                .route(
                    "/apis/batch/v1/namespaces/test/jobs/step",
                    get(|| async {
                        Json(json!({"apiVersion": "batch/v1", "kind": "Job",
                            "metadata": {"name": "step"}, "status": {}}))
                    }),
                )
                .route(
                    "/api/v1/namespaces/test/pods",
                    get(move || async move {
                        Json(json!({"apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": [{
                            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "step-x"},
                            "status": {"phase": "Pending", "conditions": [{
                                "type": "PodScheduled", "status": "False",
                                "reason": "Unschedulable", "message": message
                            }]}
                        }]}))
                    }),
                )
                .route(
                    "/api/v1/namespaces/test/events",
                    get(|| async {
                        Json(json!({"apiVersion": "v1", "kind": "EventList", "metadata": {}, "items": []}))
                    }),
                )
        };
        let full = "0/6 nodes are available: 2 node(s) didn't match Pod's node affinity/selector, \
            4 Insufficient memory.";
        let (log, _) = tokio::sync::mpsc::channel(1);
        // The autoscaler gets the whole margin to start a node.
        let placement = Duration::from_millis(400);
        let started = Instant::now();
        let e = quick(api(full), placement)
            .wait("step", Duration::from_secs(30), &log, None, false)
            .await
            .unwrap_err();
        assert!(started.elapsed() >= placement, "it waited for a node");
        let refusal = crate::room::no_room(&e).expect("no room");
        assert!(refusal.waited >= placement);
        assert!(refusal.waited <= started.elapsed());
        let why = &refusal.why;
        assert!(
            why.starts_with("no node had room for the step's pod for ") && why.ends_with(full),
            "{why}"
        );
        assert!(
            refusal.no_node,
            "the scheduler found no node with its memory"
        );

        // Too little CPU on every node is no room too, but says nothing of the pod's memory.
        let cpu = "0/6 nodes are available: 2 node(s) didn't match Pod's node affinity/selector, \
            4 Insufficient cpu.";
        let e = quick(api(cpu), Duration::from_millis(100))
            .wait("step", Duration::from_secs(30), &log, None, false)
            .await
            .unwrap_err();
        let refusal = crate::room::no_room(&e).expect("no room");
        assert!(refusal.why.ends_with(cpu), "{}", refusal.why);
        assert!(!refusal.no_node, "it waits for room");

        let tainted = "0/3 nodes are available: 3 node(s) had untolerated taint.";
        let outcome = quick(api(tainted), Duration::from_millis(100))
            .wait("step", Duration::from_millis(600), &log, None, false)
            .await
            .unwrap();
        let fault = outcome.sandbox_error.expect("a fault");
        assert!(fault.starts_with("its pod did not start within"), "{fault}");
    }

    /// The quotas come from their status, in whole units; the run pods are those labelled with a
    /// run that have not ended, with what they request and limit.
    #[tokio::test]
    async fn quotas_and_run_pods_come_from_the_namespace() {
        use axum::{Json, Router, routing::get};
        let api = Router::new()
            .route(
                "/api/v1/namespaces/test/resourcequotas",
                get(|| async {
                    Json(json!({"apiVersion": "v1", "kind": "ResourceQuotaList", "metadata": {},
                        "items": [
                            {"metadata": {"name": "qed-verify"}, "status": {
                                "hard": {"persistentvolumeclaims": "8", "requests.memory": "80Gi",
                                         "requests.cpu": "24", "services": "0"},
                                "used": {"persistentvolumeclaims": "5", "requests.memory": "30848Mi",
                                         "requests.cpu": "6250m"}}},
                            {"metadata": {"name": "not-counted-yet"},
                             "spec": {"hard": {"persistentvolumeclaims": "1"}}}
                        ]}))
                }),
            )
            .route(
                "/api/v1/namespaces/test/pods",
                get(|| async {
                    let pod = |name: &str, phase: &str| json!({
                        "metadata": {"name": name, "labels": {"qed.so/run": "r"}},
                        "spec": {"containers": [{"name": "step", "resources": {
                            "requests": {"cpu": "250m", "memory": "512Mi", "ephemeral-storage": "1Gi"},
                            "limits": {"memory": "512Mi"}}}]},
                        "status": {"phase": phase}});
                    Json(json!({"apiVersion": "v1", "kind": "PodList", "metadata": {},
                        "items": [pod("a", "Running"), pod("b", "Succeeded"), pod("c", "Pending")]}))
                }),
            );
        let cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
        let gi = 1 << 30;
        assert_eq!(
            cluster.quotas().await.unwrap(),
            vec![Quota {
                hard: BTreeMap::from([
                    ("persistentvolumeclaims".into(), 8),
                    ("requests.cpu".into(), 24_000),
                    ("requests.memory".into(), 80 * gi),
                    ("services".into(), 0),
                ]),
                used: BTreeMap::from([
                    ("persistentvolumeclaims".into(), 5),
                    ("requests.cpu".into(), 6250),
                    ("requests.memory".into(), 30848 << 20),
                ]),
            }]
        );
        let pods = cluster.run_pods().await.unwrap();
        assert_eq!(pods.len(), 2, "a pod that ended is not counted");
        assert_eq!(
            pods[0].counts,
            BTreeMap::from([
                ("count/pods".into(), 1),
                ("cpu".into(), 250),
                ("limits.memory".into(), 512 << 20),
                ("memory".into(), 512 << 20),
                ("pods".into(), 1),
                ("requests.cpu".into(), 250),
                ("requests.memory".into(), 512 << 20),
            ])
        );

        let api = Router::new().route(
            "/api/v1/namespaces/test/resourcequotas",
            get(|| async { forbidden("resourcequotas is forbidden") }),
        );
        let cluster = KubeCluster::new(kube::Client::new(api, "test"), "test");
        assert!(cluster.quotas().await.is_err());
    }

    #[test]
    fn quantities_are_whole_units() {
        assert_eq!(amount("requests.memory", "10Gi"), Some(10 << 30));
        assert_eq!(amount("requests.memory", "64Mi"), Some(64 << 20));
        assert_eq!(amount("requests.memory", "1G"), Some(1_000_000_000));
        assert_eq!(amount("requests.cpu", "250m"), Some(250));
        assert_eq!(amount("requests.cpu", "1.5"), Some(1500));
        assert_eq!(amount("pods", "16"), Some(16));
        assert_eq!(amount("pods", "lots"), None);
        assert_eq!(amount("requests.memory", "1Xi"), None);
    }

    /// A quota refusal is room another run may free, unless the request is larger than the quota
    /// allows at all: then waiting cannot help, and the step is a fault.
    #[test]
    fn a_request_larger_than_the_whole_quota_is_no_wait() {
        assert!(exceeded_quota(CLAIM_QUOTA));
        let memory = "pods \"step-x\" is forbidden: exceeded quota: qed-verify, requested: \
            limits.memory=10Gi,requests.memory=10Gi, used: limits.memory=80Gi,requests.memory=80Gi, \
            limited: limits.memory=80Gi,requests.memory=80Gi";
        assert!(exceeded_quota(memory));
        let never = "pods \"step-x\" is forbidden: exceeded quota: qed-verify, requested: \
            limits.memory=90Gi,requests.memory=90Gi, used: limits.memory=0,requests.memory=0, \
            limited: limits.memory=80Gi,requests.memory=80Gi";
        assert!(!exceeded_quota(never));
        assert!(!exceeded_quota(
            "failed quota: qed-verify: must specify limits.memory"
        ));
    }

    /// An API server with the step Job `qed-x-0001-step` of run `r`, of UID `job`, whose one pod
    /// on `node-a` names `owner` as its controller, or nothing.
    fn kept_job_cluster(job: &'static str, owner: Option<&'static str>) -> KubeCluster {
        use axum::{Json, Router, routing::get};
        let the_job = move || {
            json!({"apiVersion": "batch/v1", "kind": "Job",
                   "metadata": {"name": "qed-x-0001-step", "uid": job,
                                "labels": {"qed.so/run": "r"}},
                   "spec": {"template": {"spec": {"containers": [{"name": "step"}]}}},
                   "status": {}})
        };
        let pod = move || {
            let mut p = json!({
                "apiVersion": "v1", "kind": "Pod",
                "metadata": {"name": "qed-x-0001-step-pod",
                             "labels": {"batch.kubernetes.io/job-name": "qed-x-0001-step"}},
                "spec": {"nodeName": "node-a", "containers": [{"name": "step"}]},
                "status": {"phase": "Running"}
            });
            if let Some(uid) = owner {
                p["metadata"]["ownerReferences"] = json!([{"apiVersion": "batch/v1",
                    "kind": "Job", "name": "qed-x-0001-step", "uid": uid, "controller": true}]);
            }
            p
        };
        let api = Router::new()
            .route(
                "/apis/batch/v1/namespaces/test/jobs",
                get(move || async move {
                    Json(
                        json!({"apiVersion": "batch/v1", "kind": "JobList", "metadata": {},
                                "items": [the_job()]}),
                    )
                }),
            )
            .route(
                "/apis/batch/v1/namespaces/test/jobs/qed-x-0001-step",
                get(move || async move { Json(the_job()) }).delete(
                    move |body: String| async move {
                        // The API server deletes only the Job of the UID a precondition names.
                        let asked: serde_json::Value =
                            serde_json::from_str(&body).unwrap_or_default();
                        if asked["preconditions"]["uid"]
                            .as_str()
                            .is_some_and(|uid| uid != job)
                        {
                            (
                                axum::http::StatusCode::CONFLICT,
                                Json(json!({"apiVersion": "v1", "kind": "Status", "metadata": {},
                                        "status": "Failure", "reason": "Conflict", "code": 409,
                                        "message": "Precondition failed: UID in precondition"})),
                            )
                        } else {
                            (axum::http::StatusCode::OK, Json(the_job()))
                        }
                    },
                ),
            )
            .route(
                "/api/v1/namespaces/test/pods",
                get(move || async move {
                    Json(
                        json!({"apiVersion": "v1", "kind": "PodList", "metadata": {},
                                "items": [pod()]}),
                    )
                }),
            );
        KubeCluster::new(kube::Client::new(api, "test"), "test")
    }

    /// A worker that takes up a run counts a Job's pod only when the Job owns it by its UID: a pod
    /// that only carries the Job's name as a label, or that another Job of that name owned, is not
    /// its pod, and the Job is then not one to follow (ADR 0053).
    #[tokio::test]
    async fn a_kept_jobs_pod_is_one_the_job_owns() {
        let node = |owner| async move {
            let jobs = kept_job_cluster("job", owner)
                .jobs_of_run("r")
                .await
                .unwrap();
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0].uid, "job");
            jobs[0].node.clone()
        };
        assert_eq!(node(Some("job")).await.as_deref(), Some("node-a"));
        assert_eq!(node(Some("an-earlier-job")).await, None);
        assert_eq!(node(None).await, None);
    }

    /// A Job's pod, how it ended and its node are those of a pod the Job owns by its UID, and a
    /// removal deletes only the Job of that UID: once another Job of the same name was made, the
    /// one adopted counts as ended and gone, and the new one's pod is not its pod (ADR 0053).
    #[tokio::test]
    async fn a_jobs_end_and_node_are_those_of_a_pod_it_owns() {
        let name = "qed-x-0001-step";
        // The Job of that name now is `job`, and the running pod is its own.
        let cluster = kept_job_cluster("job", Some("job"));
        assert!(!cluster.job_ended(name, "job").await.unwrap());
        assert_eq!(
            cluster.node_of(name, Some("job")).await.unwrap().as_deref(),
            Some("node-a")
        );
        assert_eq!(
            cluster.node_of(name, None).await.unwrap().as_deref(),
            Some("node-a")
        );
        // The Job adopted was another of that name.
        assert!(cluster.job_ended(name, "the-adopted-job").await.unwrap());
        assert_eq!(
            cluster
                .node_of(name, Some("the-adopted-job"))
                .await
                .unwrap(),
            None
        );
        tokio::time::timeout(
            Duration::from_secs(5),
            cluster.remove_job(name, "the-adopted-job"),
        )
        .await
        .expect("a removal waits for no other Job's pod")
        .unwrap();
        // A pod an earlier Job of that name owned is not the Job's now.
        let earlier = kept_job_cluster("job", Some("an-earlier-job"));
        assert!(earlier.job_ended(name, "job").await.unwrap());
        assert_eq!(earlier.node_of(name, None).await.unwrap(), None);
    }

    /// A Job followed is the one adopted: one of the same name with another UID is not.
    #[tokio::test]
    async fn a_job_of_the_same_name_made_since_is_not_followed() {
        let (log, _messages) = tokio::sync::mpsc::channel(8);
        let followed = kept_job_cluster("job", Some("job"))
            .follow_job(
                "qed-x-0001-step",
                "the-adopted-job",
                Duration::from_secs(5),
                &log,
                false,
            )
            .await;
        assert!(
            format!("{:#}", followed.unwrap_err()).contains("another Job"),
            "a replaced Job"
        );
    }
}
