//! What the executor asks of Kubernetes, behind a port, and the adapter that asks the API server.
//! The worker's Role in `qed-verify` allows exactly this: Jobs and claims (create, get, list,
//! watch, delete), reading pods and their logs, and reading events.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::io::{AsyncRead, AsyncReadExt};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Event, PersistentVolumeClaim, Pod};
use kube::api::{Api, DeleteParams, ListParams, LogParams, PostParams, PropagationPolicy};
use qed_verify::local::Outcome;
use tokio::sync::mpsc::Sender;

/// A Job or a volume labelled `qed.so/run`, for reaping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Labelled {
    pub job: bool,
    pub name: String,
    pub run: String,
    pub age: Duration,
}

/// How a Job's container ended, and the node its pod ran on when it was placed.
#[derive(Debug, Clone, Default)]
pub struct Ran {
    pub outcome: Outcome,
    pub node: Option<String>,
}

#[async_trait]
pub trait Cluster: Send + Sync {
    /// Create the volume; one that exists already is fine.
    async fn create_volume(&self, pvc: &PersistentVolumeClaim) -> anyhow::Result<()>;
    /// Delete the volume; one that is gone already is fine.
    async fn delete_volume(&self, name: &str) -> anyhow::Result<()>;
    /// Create the Job, send its pod's log to `log` while it runs, wait at most `wait`, and return
    /// how its container ended, from the API server, with the pod's node. The Job and its pod are
    /// deleted afterwards.
    async fn run_job(
        &self,
        job: &Job,
        wait: Duration,
        log: &Sender<Vec<u8>>,
    ) -> anyhow::Result<Ran>;
    async fn delete_job(&self, name: &str) -> anyhow::Result<()>;
    /// The node the pod of the Job `job` is placed on, once it is. Read while the Job runs, so that
    /// the run's other pods can go there too; `None` where the cluster cannot say.
    async fn node_of(&self, _job: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// Every Job and volume labelled with a run.
    async fn labelled(&self) -> anyhow::Result<Vec<Labelled>>;
}

pub struct KubeCluster {
    jobs: Api<Job>,
    pods: Api<Pod>,
    claims: Api<PersistentVolumeClaim>,
    events: Api<Event>,
}

impl KubeCluster {
    pub fn new(client: kube::Client, namespace: &str) -> KubeCluster {
        KubeCluster {
            jobs: Api::namespaced(client.clone(), namespace),
            pods: Api::namespaced(client.clone(), namespace),
            claims: Api::namespaced(client.clone(), namespace),
            events: Api::namespaced(client, namespace),
        }
    }

    /// Why the Job cannot make its pod, from its events (an admission policy, the quota).
    async fn create_failure(&self, job: &str) -> Option<String> {
        let lp = ListParams::default().fields(&format!(
            "involvedObject.kind=Job,involvedObject.name={job},reason=FailedCreate"
        ));
        let events = self.events.list(&lp).await.ok()?;
        events
            .items
            .last()
            .and_then(|e| e.message.clone())
            .map(|m| m.chars().take(500).collect())
    }

    async fn job_failed(&self, name: &str) -> Option<(bool, String)> {
        let j = self.jobs.get(name).await.ok()?;
        let c = j.status?.conditions?;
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
        let lp = ListParams::default().labels(&format!("batch.kubernetes.io/job-name={job}"));
        Ok(self.pods.list(&lp).await?.items.into_iter().next())
    }

    async fn wait(
        &self,
        name: &str,
        wait: Duration,
        log: &Sender<Vec<u8>>,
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
            let job_failure = self.job_failed(name).await;
            match self.the_pod(name).await? {
                None => {
                    if started.elapsed() > Duration::from_secs(30)
                        && let Some(why) = self.create_failure(name).await
                    {
                        return Ok(Outcome {
                            sandbox_error: Some(format!(
                                "the cluster refused the step's pod: {why}"
                            )),
                            wall_ms: started.elapsed().as_millis() as u64,
                            ..Default::default()
                        });
                    }
                }
                Some(p) => {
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
                        break p.metadata.name.unwrap_or_default();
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
            tokio::time::sleep(Duration::from_secs(2)).await;
        };
        let lp = LogParams {
            follow: true,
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
        loop {
            let p = self.pods.get(&pod_name).await?;
            let phase = p
                .status
                .as_ref()
                .and_then(|s| s.phase.clone())
                .unwrap_or_default();
            if phase == "Succeeded" || phase == "Failed" {
                return Ok(outcome_of(
                    &p,
                    started.elapsed().as_millis() as u64,
                    log_eof,
                ));
            }
            if Instant::now() > deadline {
                return Ok(Outcome {
                    timed_out: true,
                    log_incomplete: true,
                    log_transport_interrupted: !log_eof,
                    wall_ms: started.elapsed().as_millis() as u64,
                    ..Default::default()
                });
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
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
/// signal 9), or the pod's deadline. API log completeness remains unverified.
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
            Outcome {
                exit_code: if signal.is_some() {
                    None
                } else {
                    Some(t.exit_code)
                },
                signal,
                out_of_memory: oom.then_some(0),
                timed_out: deadline,
                wall_ms,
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
    async fn create_volume(&self, pvc: &PersistentVolumeClaim) -> anyhow::Result<()> {
        match self.claims.create(&PostParams::default(), pvc).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(s)) if s.code == 409 => Ok(()),
            Err(e) => Err(e.into()),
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
    ) -> anyhow::Result<Ran> {
        let name = job
            .metadata
            .name
            .clone()
            .ok_or_else(|| anyhow::anyhow!("a Job needs a name"))?;
        self.jobs.create(&PostParams::default(), job).await?;
        let out = self.wait(&name, wait, log).await;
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
        Ok(Ran {
            outcome: out?,
            node,
        })
    }

    async fn node_of(&self, job: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .the_pod(job)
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

    async fn labelled(&self) -> anyhow::Result<Vec<Labelled>> {
        let lp = ListParams::default().labels("qed.so/run");
        let now = k8s_openapi::jiff::Timestamp::now();
        let age = |m: &k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta| {
            m.creation_timestamp
                .as_ref()
                .and_then(|t| Duration::try_from(now.duration_since(t.0)).ok())
                .unwrap_or_default()
        };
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
                age: age(&j.metadata),
            });
        }
        for c in self.claims.list(&lp).await?.items {
            out.push(Labelled {
                job: false,
                name: c.metadata.name.clone().unwrap_or_default(),
                run: run(&c.metadata),
                age: age(&c.metadata),
            });
        }
        Ok(out)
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
            .run_job(&job, Duration::from_secs(5), &log)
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
    async fn a_finished_pod_supplies_its_exit_even_when_the_job_failed() {
        use axum::{Json, Router, routing::get};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        fn finished_pod() -> serde_json::Value {
            json!({
                "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "step"},
                "status": {"phase": "Failed", "containerStatuses": [{
                    "name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "",
                    "state": {"terminated": {"exitCode": 1}}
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
                            "apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": "step"},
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
            .wait("step", Duration::from_secs(3), &log)
            .await
            .unwrap();
        assert_eq!(outcome.exit_code, Some(1));
        assert!(outcome.sandbox_error.is_none());
        assert!(outcome.log_incomplete);
        assert!(!outcome.log_transport_interrupted);
        assert_eq!(messages.try_recv().unwrap(), diagnostic.as_bytes());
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
            .wait("step", Duration::from_secs(1), &log)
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
        let bad: Pod = serde_json::from_value(json!({"status": {"phase": "Pending", "containerStatuses": [
            {"name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "", "state": {"waiting": {"reason": "CreateContainerConfigError", "message": "no such path"}}}]}}))
        .unwrap();
        assert!(start_failure(&bad).unwrap().contains("no such path"));
        let pulling: Pod = serde_json::from_value(json!({"status": {"phase": "Pending", "containerStatuses": [
            {"name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "", "state": {"waiting": {"reason": "ContainerCreating"}}}]}}))
        .unwrap();
        assert_eq!(start_failure(&pulling), None);
    }
}
