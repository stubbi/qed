//! The cluster as slots use it: bare pods in `qed-verify`, the attach stream to them, and a watch
//! of their end (docs/verification.md, "Slots").
//!
//! The worker's Role there allows `pods` `create`, `get`, `list`, `watch` and `delete`, and
//! `pods/attach` `create` and `get` (the API server authorizes a WebSocket attach as `get`). The
//! admission policy `qed-verify-sandboxed` admits a slot pod (label `qed.so/step: slot`, name
//! `qed-slot-…`) only with the rules of [`super::pod`].

use std::time::Duration;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use k8s_openapi::api::core::v1::{Pod, ResourceQuota};
use kube::api::{AttachParams, DeleteParams, ListParams, PostParams, WatchEvent, WatchParams};
use kube::{Api, Client};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::kube::Quota;

/// A slot pod as the cluster lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotPod {
    pub name: String,
    /// The listed revision. A pod still pending in the list can start before a delete reaches it.
    pub version: String,
    /// `qed.so/slot-owner`: the worker process that made it.
    pub owner: Option<String>,
    /// The pod's phase; empty when the cluster did not say.
    pub phase: String,
    /// Seconds since the pod was made.
    pub age_secs: u64,
    /// Seconds since the kubelet started its clock, if it reported a start.
    pub active_secs: Option<u64>,
    /// This pod's activeDeadlineSeconds, including its owner's margin to read the exit.
    pub deadline_secs: u64,
}

/// How a slot's container ended, as the API server reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    pub code: i32,
    pub signal: Option<i32>,
    /// `Completed`, `Error`, `OOMKilled`, …
    pub reason: Option<String>,
}

/// The streams of one attach. Dropping `stdin` closes the slot's standard input.
pub struct Attached {
    pub stdin: Box<dyn AsyncWrite + Send + Unpin>,
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
    pub stderr: Box<dyn AsyncRead + Send + Unpin>,
    /// What keeps the streams open; dropped once they are done with.
    pub hold: Box<dyn std::any::Any + Send>,
}

/// What slots need of the cluster.
#[async_trait]
pub trait SlotCluster: Send + Sync {
    async fn create(&self, pod: &Pod) -> anyhow::Result<()>;
    /// Wait until the pod's container runs. An error when it ended or `within` passed first.
    async fn running(&self, name: &str, within: Duration) -> anyhow::Result<()>;
    /// Attach to the pod's container with standard input, output and error.
    async fn attach(&self, name: &str) -> anyhow::Result<Attached>;
    /// Wait, by a watch, until the pod's container ended, and say how.
    async fn ended(&self, name: &str, within: Duration) -> anyhow::Result<Exit>;
    /// When a refill found an abandoned pod, delete only the revision it inspected.
    async fn delete(&self, name: &str, version: Option<&str>) -> anyhow::Result<()>;
    /// The pods labelled `qed.so/step: slot`.
    async fn list(&self) -> anyhow::Result<Vec<SlotPod>>;
    async fn quotas(&self) -> anyhow::Result<Vec<Quota>>;
}

/// [`SlotCluster`] on a Kubernetes API server.
pub struct KubeSlotCluster {
    pods: Api<Pod>,
    quotas: Api<ResourceQuota>,
}

impl KubeSlotCluster {
    pub fn new(client: Client, namespace: &str) -> KubeSlotCluster {
        KubeSlotCluster {
            pods: Api::namespaced(client.clone(), namespace),
            quotas: Api::namespaced(client, namespace),
        }
    }

    /// Wait until `done` says something of the pod, by a watch from the pod as it is now.
    async fn until<T>(
        &self,
        name: &str,
        within: Duration,
        done: impl Fn(&Pod) -> Option<anyhow::Result<T>>,
    ) -> anyhow::Result<T> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let pod = self.pods.get(name).await?;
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
            let mut events = self.pods.watch(&wp, &version).await?.boxed();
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
}

/// The first container's state: running, or how it ended.
fn container_state(pod: &Pod) -> (bool, Option<Exit>) {
    let Some(status) = pod
        .status
        .as_ref()
        .and_then(|s| s.container_statuses.as_ref())
        .and_then(|c| c.first())
    else {
        return (false, None);
    };
    let state = status.state.as_ref();
    let running = state.and_then(|s| s.running.as_ref()).is_some();
    let ended = state.and_then(|s| s.terminated.as_ref()).map(|t| Exit {
        code: t.exit_code,
        signal: t.signal,
        reason: t.reason.clone(),
    });
    (running, ended)
}

fn phase(pod: &Pod) -> String {
    pod.status
        .as_ref()
        .and_then(|s| s.phase.clone())
        .unwrap_or_default()
}

#[async_trait]
impl SlotCluster for KubeSlotCluster {
    async fn create(&self, pod: &Pod) -> anyhow::Result<()> {
        self.pods.create(&PostParams::default(), pod).await?;
        Ok(())
    }

    async fn running(&self, name: &str, within: Duration) -> anyhow::Result<()> {
        self.until(name, within, |pod| {
            let (running, ended) = container_state(pod);
            if running {
                return Some(Ok(()));
            }
            let p = phase(pod);
            if ended.is_some() || p == "Succeeded" || p == "Failed" {
                return Some(Err(anyhow::anyhow!(
                    "slot {name} ended before it was ready ({p})"
                )));
            }
            None
        })
        .await
    }

    async fn attach(&self, name: &str) -> anyhow::Result<Attached> {
        let ap = AttachParams::default()
            .container("slot")
            .stdin(true)
            .stdout(true)
            .stderr(true);
        let mut attached = self.pods.attach(name, &ap).await?;
        let stdin = attached
            .stdin()
            .ok_or_else(|| anyhow::anyhow!("the attach has no standard input"))?;
        let stdout = attached
            .stdout()
            .ok_or_else(|| anyhow::anyhow!("the attach has no standard output"))?;
        let stderr = attached
            .stderr()
            .ok_or_else(|| anyhow::anyhow!("the attach has no standard error"))?;
        Ok(Attached {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr: Box::new(stderr),
            hold: Box::new(attached),
        })
    }

    async fn ended(&self, name: &str, within: Duration) -> anyhow::Result<Exit> {
        self.until(name, within, |pod| container_state(pod).1.map(Ok))
            .await
    }

    async fn delete(&self, name: &str, version: Option<&str>) -> anyhow::Result<()> {
        let dp = DeleteParams {
            grace_period_seconds: Some(0),
            preconditions: version.map(|v| kube::api::Preconditions {
                resource_version: Some(v.to_owned()),
                ..Default::default()
            }),
            ..DeleteParams::default()
        };
        match self.pods.delete(name, &dp).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    async fn list(&self) -> anyhow::Result<Vec<SlotPod>> {
        let lp = ListParams::default().labels("qed.so/step=slot");
        let now = chrono::Utc::now().timestamp();
        Ok(self
            .pods
            .list(&lp)
            .await?
            .items
            .iter()
            .filter_map(|p| {
                let name = p.metadata.name.clone()?;
                let made = p
                    .metadata
                    .creation_timestamp
                    .as_ref()
                    .map(|t| t.0.as_second());
                Some(SlotPod {
                    name,
                    version: p
                        .metadata
                        .resource_version
                        .clone()
                        .filter(|v| !v.is_empty())?,
                    owner: p
                        .metadata
                        .labels
                        .as_ref()
                        .and_then(|l| l.get(super::OWNER_LABEL).cloned()),
                    phase: phase(p),
                    age_secs: made.map(|m| (now - m).max(0) as u64).unwrap_or(0),
                    active_secs: p
                        .status
                        .as_ref()
                        .and_then(|s| s.start_time.as_ref())
                        .map(|t| (now - t.0.as_second()).max(0) as u64),
                    deadline_secs: p
                        .spec
                        .as_ref()
                        .and_then(|spec| spec.active_deadline_seconds)
                        .and_then(|seconds| u64::try_from(seconds).ok())
                        .filter(|seconds| *seconds > 0)
                        .unwrap_or(super::MAX_DEADLINE_SECS),
                })
            })
            .collect())
    }

    async fn quotas(&self) -> anyhow::Result<Vec<Quota>> {
        let quotas = self.quotas.list(&ListParams::default()).await?;
        Ok(quotas
            .items
            .iter()
            .filter_map(crate::kube::cluster::quota_of)
            .collect())
    }
}

/// Read `r` to its end into memory, at most `cap` bytes; more is an error.
pub(super) async fn read_capped(
    mut r: impl AsyncRead + Unpin,
    cap: u64,
    mut each: impl FnMut(&[u8]) -> anyhow::Result<()>,
) -> anyhow::Result<u64> {
    use tokio::io::AsyncReadExt;
    let mut buf = vec![0u8; 64 << 10];
    let mut total = 0u64;
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            return Ok(total);
        }
        total += n as u64;
        anyhow::ensure!(total <= cap, "the stream is longer than {cap} bytes");
        each(&buf[..n])?;
    }
}
