//! Bare kernel pods for checks of submitted exports (ADR 0056). The attach stream carries the
//! request once. Only the API server's terminal status for this pod's UID can supply a verdict.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use async_trait::async_trait;
use futures::io::AsyncReadExt;
use k8s_openapi::api::core::v1::{Pod, PodSpec};
use kube::api::{AttachParams, DeleteParams, ListParams, LogParams, PostParams, Preconditions};
use tokio::io::AsyncWriteExt;
use tokio::time::{Instant, timeout, timeout_at};

use super::{KubeCluster, no_node, outcome_of, refused, until};
use crate::check_run::steps::{
    Created, KERNEL_CPU, MAX_STDIN_BYTES, NAME_PREFIX, PodCluster, PodEnd, START_MARGIN,
    STEP_LABEL, pod_name,
};
use crate::room::NoRoom;

const API_WAIT: Duration = Duration::from_secs(30);
const LOG_BYTES: i64 = 64 << 10;

/// Kubernetes fills in scheduling, resource and termination defaults. Compare the execution
/// inputs to the worker's request, including the read-only library mount and the verifier
/// image. A Pod's image can change without changing its UID.
fn same_execution(actual: &PodSpec, requested: &PodSpec) -> bool {
    let ([a], [r]) = (
        actual.containers.as_slice(),
        requested.containers.as_slice(),
    ) else {
        return false;
    };
    actual.runtime_class_name == requested.runtime_class_name
        && actual.active_deadline_seconds == requested.active_deadline_seconds
        && actual.restart_policy == requested.restart_policy
        && actual.automount_service_account_token == requested.automount_service_account_token
        && actual.enable_service_links == requested.enable_service_links
        && !actual.host_network.unwrap_or(false)
        && !actual.host_ipc.unwrap_or(false)
        && !actual.host_pid.unwrap_or(false)
        && !actual.share_process_namespace.unwrap_or(false)
        && actual.security_context == requested.security_context
        && actual.init_containers == requested.init_containers
        && actual.ephemeral_containers == requested.ephemeral_containers
        && actual.volumes == requested.volumes
        && a.name == STEP_LABEL
        && a.image == r.image
        && a.command == r.command
        && a.args == r.args
        && a.working_dir == r.working_dir
        && a.env == r.env
        && a.env_from == r.env_from
        && a.stdin == r.stdin
        && a.stdin_once == r.stdin_once
        && !a.tty.unwrap_or(false)
        // The container's wall time bounds its charge only under the one-CPU limit.
        && a.resources.as_ref().and_then(|r| r.limits.as_ref())
            .and_then(|limits| limits.get("cpu")).is_some_and(|cpu| cpu.0 == KERNEL_CPU)
        && a.volume_mounts == r.volume_mounts
        && a.volume_devices == r.volume_devices
        && a.security_context == r.security_context
        && a.lifecycle == r.lifecycle
        && a.startup_probe == r.startup_probe
        && a.readiness_probe == r.readiness_probe
        && a.liveness_probe == r.liveness_probe
}

/// An API watch is by name. Reject replacement, deletion, restarts and ambiguous containers.
fn check(pod: &Pod, made: &Created) -> anyhow::Result<()> {
    ensure!(
        pod.metadata.name.as_ref() == Some(&made.name)
            && pod.metadata.uid.as_ref() == Some(&made.uid)
            && pod.metadata.deletion_timestamp.is_none(),
        "kernel pod {} disappeared or changed identity",
        made.name
    );
    ensure!(
        pod.spec
            .as_ref()
            .is_some_and(|s| same_execution(s, &made.requested)),
        "kernel pod {} changed execution settings",
        made.name
    );
    if let Some(statuses) = pod
        .status
        .as_ref()
        .and_then(|s| s.container_statuses.as_ref())
    {
        ensure!(
            statuses.is_empty()
                || matches!(statuses.as_slice(), [c] if c.name == STEP_LABEL && c.restart_count == 0),
            "unexpected container or restart in kernel pod {}",
            made.name
        );
    }
    Ok(())
}

fn running(pod: &Pod, made: &Created) -> Option<anyhow::Result<()>> {
    if let Err(e) = check(pod, made) {
        return Some(Err(e));
    }
    let status = pod.status.as_ref()?;
    if matches!(status.phase.as_deref(), Some("Failed" | "Succeeded")) {
        return Some(Err(anyhow::anyhow!(
            "kernel pod {} ended before attach",
            made.name
        )));
    }
    let state = status
        .container_statuses
        .as_ref()?
        .first()?
        .state
        .as_ref()?;
    state.running.as_ref().map(|_| Ok(()))
}

/// Wait for a terminal phase as well as a terminated container. The pod's reason distinguishes
/// a deadline from a signal. A broken runtime must never become a rejection or an acceptance.
fn ended(pod: &Pod, made: &Created) -> Option<anyhow::Result<PodEnd>> {
    if let Err(e) = check(pod, made) {
        return Some(Err(e));
    }
    let status = pod.status.as_ref()?;
    let success = match status.phase.as_deref()? {
        "Succeeded" => true,
        "Failed" => false,
        _ => return None,
    };
    let outcome = outcome_of(pod, 0, false);
    let reason = status
        .container_statuses
        .as_ref()
        .and_then(|s| s.first())
        .and_then(|s| s.state.as_ref())
        .and_then(|s| s.terminated.as_ref())
        .and_then(|t| t.reason.clone());
    if !outcome.timed_out
        && (outcome.runtime_error_exit
            || status.reason.is_some()
            || success != (outcome.exit_code == Some(0))
            || !matches!(
                (success, reason.as_deref()),
                (_, None) | (true, Some("Completed")) | (false, Some("Error" | "OOMKilled"))
            ))
    {
        return Some(Err(anyhow::anyhow!(
            "unexpected terminal status of kernel pod {}",
            made.name
        )));
    }
    // qed-verify export-check reserves 0 and 1 for the kernel, and 124 for its CPU limit.
    // A refused request (2), closed environment (3), malformed input (4), crash (5), wrapper
    // error (64) or kill cannot reject a proof. A pod deadline takes precedence over any exit.
    let deadline_exceeded = outcome.timed_out || outcome.exit_code == Some(124);
    Some(Ok(PodEnd {
        exit_code: outcome
            .exit_code
            .filter(|code| !deadline_exceeded && matches!(code, 0 | 1)),
        signal: outcome.signal,
        reason,
        container_wall_ms: outcome.container_wall_ms,
        deadline_exceeded,
        log: Vec::new(),
    }))
}

/// A timed-out POST may have succeeded, and a bare pod has no Job TTL. Keep even terminal
/// pods for the entire execution window plus two minutes for API calls, log reads and skew.
/// Never remove another controller's pod, even one carrying the same labels.
fn stale(pod: &Pod, running: &HashSet<String>, now: i64) -> Option<Created> {
    use qed_core::export_check::{KERNEL_CPU_SECS, STEP_LIMIT_SECS};

    let meta = &pod.metadata;
    let labels = meta.labels.as_ref()?;
    let run = labels.get("qed.so/run")?;
    let id = uuid::Uuid::parse_str(run).ok()?;
    let name = meta.name.as_ref()?;
    let (_, index) = name.rsplit_once('-')?;
    let uid = meta.uid.as_ref()?;
    let age =
        u64::try_from(now.checked_sub(meta.creation_timestamp.as_ref()?.0.as_second())?).ok()?;
    let spec = pod.spec.as_ref()?;
    let limit = u64::try_from(spec.active_deadline_seconds?).ok()?;
    if uid.is_empty()
        || meta.deletion_timestamp.is_some()
        || meta
            .owner_references
            .as_ref()
            .is_some_and(|r| !r.is_empty())
        || labels.get("qed.so/step")? != STEP_LABEL
        || labels.get("app.kubernetes.io/name")? != "qed-verify-kernel"
        || *run != id.to_string()
        || running.contains(run)
        || *name != pod_name(id, index.parse().ok()?)
        || !matches!(spec.containers.as_slice(), [c] if c.name == STEP_LABEL)
        || spec.restart_policy.as_deref() != Some("Never")
        || !matches!(limit, KERNEL_CPU_SECS | STEP_LIMIT_SECS)
        || age < START_MARGIN.as_secs() + limit + 120
    {
        return None;
    }
    Some(Created {
        name: name.clone(),
        uid: uid.clone(),
        requested: spec.clone().into(),
    })
}

impl KubeCluster {
    async fn delete_kernel(&self, made: &Created) -> anyhow::Result<bool> {
        let params = DeleteParams {
            grace_period_seconds: Some(0),
            preconditions: Some(Preconditions {
                uid: Some(made.uid.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        match timeout(API_WAIT, self.pods.delete(&made.name, &params)).await? {
            Ok(_) => Ok(true),
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    async fn wait_kernel(&self, made: &Created) -> anyhow::Result<()> {
        let start = Instant::now();
        let wait = self.patience.placement.min(START_MARGIN);
        let ready = until(&self.pods, &made.name, wait, |p| running(p, made));
        let result = timeout(wait, ready)
            .await
            .context("waiting for kernel pod")
            .and_then(|r| r);
        // Give the autoscaler its startup margin. Only a current capacity refusal is retriable.
        if result.is_err() && start.elapsed() >= wait {
            let pod = timeout(API_WAIT, self.pods.get(&made.name)).await??;
            check(&pod, made)?;
            if let Some((why, memory)) = no_node(&pod) {
                return Err(if memory {
                    NoRoom::for_no_node(why, start.elapsed())
                } else {
                    NoRoom::new(why, start.elapsed())
                }
                .into());
            }
        }
        result
    }

    async fn send_kernel(
        &self,
        made: &Created,
        input: &[u8],
        deadline: Instant,
    ) -> anyhow::Result<()> {
        let params = AttachParams::default()
            .container(STEP_LABEL)
            .stdin(true)
            .stdout(false)
            .stderr(false);
        let mut attached = timeout_at(deadline, self.pods.attach(&made.name, &params)).await??;
        let mut stdin = attached.stdin().context("missing kernel standard input")?;
        // Taking the status before joining keeps kube's status channel open. A successful write
        // alone means only that the local buffer accepted these bytes.
        let status = attached
            .take_status()
            .context("missing kernel attach status channel")?;
        let sent = timeout_at(deadline, async {
            // Attach takes a name and has no UID precondition. Re-read the current pod after
            // the WebSocket is established, before even one byte of a private input is sent.
            // A replacement in between has another UID. This socket cannot follow a later one.
            let current = self.pods.get(&made.name).await?;
            running(&current, made).context("kernel no longer running after attach")??;
            stdin.write_all(input).await?;
            stdin.shutdown().await?;
            let reply = status.await.context("kernel attach ended without status")?;
            ensure!(
                reply.status.as_deref() == Some("Success"),
                "kernel attach failed"
            );
            Ok::<_, anyhow::Error>(())
        })
        .await;
        if !matches!(sent, Ok(Ok(()))) {
            attached.abort();
        }
        sent??;
        timeout_at(deadline, attached.join()).await??;
        Ok(())
    }

    /// Diagnostic bytes only. Limit both the server request and the local read. Check the UID
    /// again after the name-based read before associating any bytes with a private check.
    async fn kernel_log(&self, made: &Created) -> anyhow::Result<Vec<u8>> {
        let lp = LogParams {
            container: Some(STEP_LABEL.into()),
            limit_bytes: Some(LOG_BYTES),
            ..Default::default()
        };
        let mut log = Vec::new();
        let stream = self.pods.log_stream(&made.name, &lp).await?;
        stream.take(LOG_BYTES as u64).read_to_end(&mut log).await?;
        check(&self.pods.get(&made.name).await?, made)?;
        Ok(log)
    }
}

#[async_trait]
impl PodCluster for KubeCluster {
    async fn create(&self, pod: &Pod) -> anyhow::Result<Created> {
        let name = pod.metadata.name.as_ref().context("unnamed kernel pod")?;
        ensure!(name.starts_with(NAME_PREFIX), "unexpected kernel pod name");
        let requested = pod.spec.as_ref().context("missing kernel pod spec")?;
        // Never adopt a pod on conflict. A timed-out POST is not proof of ownership either.
        let created = timeout(API_WAIT, self.pods.create(&PostParams::default(), pod))
            .await
            .context("creating kernel pod")?
            .map_err(|e| refused(e, "the kernel pod"))?;
        ensure!(
            created.metadata.name.as_ref() == Some(name),
            "kernel pod name changed"
        );
        let uid = created
            .metadata
            .uid
            .clone()
            .filter(|s| !s.is_empty())
            .context("missing kernel pod UID")?;
        let made = Created {
            name: name.clone(),
            uid,
            requested: requested.clone().into(),
        };
        // The caller has no cleanup guard until this method succeeds.
        if let Err(error) = check(&created, &made) {
            self.delete(&made).await;
            return Err(error);
        }
        Ok(made)
    }

    async fn run(&self, made: &Created, input: &[u8], within: Duration) -> anyhow::Result<PodEnd> {
        ensure!(input.len() <= MAX_STDIN_BYTES, "kernel input too long");
        let deadline = Instant::now() + within;
        timeout_at(deadline, self.wait_kernel(made)).await??;
        self.send_kernel(made, input, deadline).await?;
        let left = deadline.saturating_duration_since(Instant::now());
        let end = until(&self.pods, &made.name, left, |p| ended(p, made));
        let mut end = timeout_at(deadline, end).await??;
        if let Ok(Ok(log)) = timeout(Duration::from_secs(5), self.kernel_log(made)).await {
            end.log = log;
        }
        Ok(end)
    }

    async fn delete(&self, made: &Created) {
        if let Err(error) = self.delete_kernel(made).await {
            tracing::warn!(pod = %made.name, %error, "could not delete kernel pod");
        }
    }

    async fn reap_kernels(&self, running: &HashSet<String>) -> anyhow::Result<usize> {
        // Keep housekeeping responsive, including when a previous sweep stopped mid-page.
        timeout(Duration::from_secs(5), async {
            let now = chrono::Utc::now().timestamp();
            let mut list = ListParams::default()
                .labels("qed.so/step=kernel,app.kubernetes.io/name=qed-verify-kernel,qed.so/run")
                .limit(128);
            let mut removed = 0;
            loop {
                let page = self.pods.list(&list).await?;
                for pod in page.items.iter().filter_map(|p| stale(p, running, now)) {
                    if self.delete_kernel(&pod).await? {
                        removed += 1;
                        if removed == 32 {
                            return Ok(removed);
                        }
                    }
                }
                let Some(next) = page.metadata.continue_.filter(|t| !t.is_empty()) else {
                    return Ok(removed);
                };
                list = list.continue_token(&next);
            }
        })
        .await
        .context("reaping old kernel pods")?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        http::StatusCode,
        routing::{get, post},
    };
    use serde_json::{Value, json};

    const PODS: &str = "/api/v1/namespaces/test/pods";
    const POD: &str = "/api/v1/namespaces/test/pods/qed-kernel-example";

    fn requested() -> PodSpec {
        use crate::check_run::steps::{OneShot, PodSettings, kernel_pod};
        let settings = PodSettings {
            namespace: "test".into(),
            image: format!("ghcr.io/stubbi/qed-verify@sha256:{}", "a".repeat(64)),
            runtime_class: "gvisor-qed".into(),
            memory: "4Gi".into(),
            pool: ("role".into(), "lean".into()),
            ..Default::default()
        };
        let shot = OneShot {
            argv: vec!["/usr/local/bin/qed-verify".into(), "export-check".into()],
            env: vec![("QED_EXPORT_CHECKS".into(), "approved".into())],
            stdin: vec![],
        };
        kernel_pod(
            &settings,
            "qed-kernel-example",
            uuid::Uuid::nil(),
            "approved",
            &format!("ghcr.io/stubbi/qed-env@sha256:{}", "b".repeat(64)),
            &shot,
            Duration::from_secs(30),
        )
        .unwrap()
        .spec
        .unwrap()
    }

    fn made() -> Created {
        Created {
            name: "qed-kernel-example".into(),
            uid: "original".into(),
            requested: requested().into(),
        }
    }

    fn cluster(api: Router) -> KubeCluster {
        KubeCluster::new(kube::Client::new(api, "test"), "test")
    }

    fn pod(phase: &str, state: Value) -> Pod {
        serde_json::from_value(json!({
            "metadata":{"name":made().name, "uid":made().uid, "resourceVersion":"123"},
            "spec": requested(),
            "status":{"phase":phase, "containerStatuses":[{
                "name":"kernel", "ready":false, "restartCount":0, "image":"verify",
                "imageID":"verify-id", "state":state
            }]}
        }))
        .unwrap()
    }

    fn terminal(phase: &str, code: i32, reason: &str) -> Pod {
        pod(
            phase,
            json!({"terminated":{"exitCode":code, "reason":reason,
            "startedAt":"2026-01-02T03:04:05Z", "finishedAt":"2026-01-02T03:04:08Z"}}),
        )
    }

    #[test]
    fn admission_defaults_are_allowed_but_the_kernel_and_library_must_match() {
        let mut p = terminal("Succeeded", 0, "Completed");
        let s = p.spec.as_mut().unwrap();
        s.node_name = Some("node-1".into());
        s.scheduler_name = Some("default-scheduler".into());
        s.share_process_namespace = Some(false);
        s.service_account_name = Some("default".into());
        s.containers[0].termination_message_path = Some("/dev/termination-log".into());
        s.containers[0].tty = None; // Kubernetes omits a false tty.
        assert_eq!(ended(&p, &made()).unwrap().unwrap().exit_code, Some(0));
        for (field, changed) in [
            ("/spec/containers/0/image", json!("other")),
            ("/spec/containers/0/command/1", json!("other")),
            ("/spec/containers/0/args", json!(["other"])),
            ("/spec/containers/0/env/0/value", json!("other")),
            ("/spec/volumes/1/image/reference", json!("other")),
            ("/spec/containers/0/volumeMounts/1/subPath", json!("other")),
            ("/spec/containers/0/volumeMounts/1/readOnly", json!(false)),
            ("/spec/runtimeClassName", json!("other")),
            ("/spec/hostNetwork", json!(true)),
            ("/spec/hostIPC", json!(true)),
            ("/spec/hostPID", json!(true)),
            ("/spec/shareProcessNamespace", json!(true)),
            ("/spec/containers/0/resources/limits/cpu", json!("2")),
            ("/spec/containers/0/resources/limits", Value::Null),
            ("/spec/containers/0/stdinOnce", json!(false)),
            (
                "/spec/initContainers",
                json!([{"name":"injected","image":"other"}]),
            ),
            ("/spec", Value::Null),
        ] {
            let mut mutated = serde_json::to_value(&p).unwrap();
            let (path, key) = field.rsplit_once('/').unwrap();
            if let Some(value) = mutated.pointer_mut(field) {
                *value = changed;
            } else {
                mutated.pointer_mut(path).unwrap()[key] = changed;
            }
            let altered: Pod = serde_json::from_value(mutated).unwrap();
            assert!(ended(&altered, &made()).unwrap().is_err(), "{field}");
        }
    }

    #[tokio::test]
    async fn admission_that_changes_the_command_is_deleted_before_attach() {
        let (deleted, mut requests) = tokio::sync::mpsc::channel(1);
        let api = Router::new()
            .route(
                PODS,
                post(|| async {
                    let mut changed = pod("Pending", json!({}));
                    changed.spec.as_mut().unwrap().containers[0].command =
                        Some(vec!["other".into()]);
                    Json(changed)
                }),
            )
            .route(
                POD,
                axum::routing::delete(move |body: String| async move {
                    deleted
                        .send(serde_json::from_str::<Value>(&body).unwrap())
                        .await
                        .unwrap();
                    Json(pod("Pending", json!({})))
                }),
            );
        let mut wanted = pod("Pending", json!({}));
        wanted.metadata.uid = None;
        assert!(cluster(api).create(&wanted).await.is_err());
        assert_eq!(
            requests.try_recv().unwrap()["preconditions"]["uid"],
            made().uid
        );
    }

    #[test]
    fn only_a_terminal_kernel_of_the_original_uid_can_decide() {
        let p = terminal("Succeeded", 0, "Completed");
        let end = ended(&p, &made()).unwrap().unwrap();
        assert_eq!(
            (end.exit_code, end.container_wall_ms),
            (Some(0), Some(3000))
        );
        assert!(running(&p, &made()).unwrap().is_err());
        let reject = terminal("Failed", 1, "Error");
        assert_eq!(ended(&reject, &made()).unwrap().unwrap().exit_code, Some(1));
        for code in [2, 3, 4, 5, 64, 137] {
            let other = terminal("Failed", code, "Error");
            let end = ended(&other, &made()).unwrap().unwrap();
            assert_eq!((end.exit_code, end.deadline_exceeded), (None, false));
        }
        assert!(ended(&terminal("Running", 0, "Completed"), &made()).is_none());
        for bad in [
            terminal("Failed", 0, "Completed"),
            terminal("Failed", 1, "Completed"),
            terminal("Succeeded", 0, "Error"),
            terminal("Failed", 128, "Error"),
            terminal("Failed", 1, "StartError"),
            terminal("Succeeded", 1, "Error"),
        ] {
            assert!(ended(&bad, &made()).unwrap().is_err());
        }
        let mut replaced = p.clone();
        replaced.metadata.uid = Some("different".into());
        assert!(ended(&replaced, &made()).unwrap().is_err());
        assert!(running(&replaced, &made()).unwrap().is_err());
        let mut restarted = p;
        restarted
            .status
            .as_mut()
            .unwrap()
            .container_statuses
            .as_mut()
            .unwrap()[0]
            .restart_count = 1;
        assert!(ended(&restarted, &made()).unwrap().is_err());
    }

    #[test]
    fn pod_deadline_and_kills_come_from_status() {
        let cpu = terminal("Failed", 124, "Error");
        let end = ended(&cpu, &made()).unwrap().unwrap();
        assert_eq!((end.exit_code, end.deadline_exceeded), (None, true));
        let mut late = terminal("Failed", 1, "Error");
        late.status.as_mut().unwrap().reason = Some("DeadlineExceeded".into());
        let end = ended(&late, &made()).unwrap().unwrap();
        assert_eq!((end.exit_code, end.deadline_exceeded), (None, true));
        let signalled = pod(
            "Failed",
            json!({"terminated":{"exitCode":1,"signal":15,
            "startedAt":"2026-01-02T03:04:05Z","finishedAt":"2026-01-02T03:04:08Z"}}),
        );
        let end = ended(&signalled, &made()).unwrap().unwrap();
        assert_eq!((end.exit_code, end.signal), (None, Some(15)));
        let killed = terminal("Failed", 137, "OOMKilled");
        let end = ended(&killed, &made()).unwrap().unwrap();
        assert_eq!((end.exit_code, end.signal), (None, Some(9)));
        let broken = pod("Succeeded", json!({"terminated":{"exitCode":0}}));
        assert!(
            ended(&broken, &made())
                .unwrap()
                .unwrap()
                .container_wall_ms
                .is_none()
        );
    }

    #[tokio::test]
    async fn create_and_delete_are_bound_to_the_api_uid() {
        let (deleted, mut requests) = tokio::sync::mpsc::channel(1);
        let api = Router::new()
            .route(PODS, post(|| async { Json(pod("Pending", json!({}))) }))
            .route(
                POD,
                axum::routing::delete(move |body: String| async move {
                    deleted
                        .send(serde_json::from_str::<Value>(&body).unwrap())
                        .await
                        .unwrap();
                    Json(pod("Pending", json!({})))
                }),
            );
        let k = cluster(api);
        let mut wanted = pod("Pending", json!({}));
        wanted.metadata.uid = None;
        let created = k.create(&wanted).await.unwrap();
        assert_eq!(created.uid, made().uid);
        k.delete(&created).await;
        let body = requests.try_recv().unwrap();
        assert_eq!(body["preconditions"]["uid"], made().uid);
        assert_eq!(body["gracePeriodSeconds"], 0);
    }

    fn leftover(index: u32) -> Pod {
        let run = uuid::Uuid::nil();
        serde_json::from_value(json!({
            "metadata":{"name":pod_name(run, index), "uid":format!("uid-{index}"),
                "creationTimestamp":"2020-01-01T00:00:00Z",
                "labels":{"qed.so/step":"kernel", "qed.so/run":run,
                    "app.kubernetes.io/name":"qed-verify-kernel"}},
            "spec":{"activeDeadlineSeconds":30, "restartPolicy":"Never",
                "containers":[{"name":"kernel"}]},
            "status":{"phase":"Pending"}
        }))
        .unwrap()
    }

    #[test]
    fn only_old_bare_kernel_pods_of_ended_runs_are_reaped() {
        let old = leftover(1);
        let created = old
            .metadata
            .creation_timestamp
            .as_ref()
            .unwrap()
            .0
            .as_second();
        let now = created + 600 + 30 + 120;
        let none = HashSet::new();
        assert!(stale(&old, &none, now - 1).is_none());
        assert_eq!(stale(&old, &none, now).unwrap().uid, "uid-1");
        let active = HashSet::from([uuid::Uuid::nil().to_string()]);
        assert!(stale(&old, &active, now).is_none());
        let mut long = old.clone();
        long.spec.as_mut().unwrap().active_deadline_seconds = Some(1800);
        assert!(stale(&long, &none, now).is_none());
        let mut other = old.clone();
        other.metadata.name = Some("qed-kernel-elsewhere".into());
        assert!(stale(&other, &none, now).is_none());
        let mut owned = old.clone();
        owned.metadata.owner_references = Some(vec![Default::default()]);
        assert!(stale(&owned, &none, now).is_none());
        let mut slot = old;
        slot.metadata
            .labels
            .as_mut()
            .unwrap()
            .insert("qed.so/step".into(), "slot".into());
        assert!(stale(&slot, &none, now).is_none());
    }

    #[tokio::test]
    async fn reaper_follows_pages_and_stops_at_its_delete_budget() {
        let api = Router::new()
            .route(PODS, get(|uri: axum::http::Uri| async move {
                let query = uri.query().unwrap();
                assert!(query.contains("limit=128") && query.contains("labelSelector="));
                if query.contains("continue=next") {
                    Json(json!({"kind":"PodList","metadata":{},
                        "items":(1..=33).map(leftover).collect::<Vec<_>>()}))
                } else {
                    Json(json!({"kind":"PodList","metadata":{"continue":"next"},"items":[]}))
                }
            }))
            .route(&format!("{PODS}/{{name}}"), axum::routing::delete(
                |axum::extract::Path(name): axum::extract::Path<String>, body: String| async move {
                    let index = name.rsplit_once('-').unwrap().1.parse::<u32>().unwrap();
                    let body: Value = serde_json::from_str(&body).unwrap();
                    assert_eq!(body["preconditions"]["uid"], format!("uid-{index}"));
                    Json(leftover(index))
                }
            ));
        assert_eq!(
            cluster(api).reap_kernels(&HashSet::new()).await.unwrap(),
            32
        );
    }

    #[tokio::test]
    async fn only_capacity_refusals_wait_for_room() {
        for (message, capacity) in [
            ("exceeded quota: qed-verify", true),
            ("admission denied", false),
        ] {
            let api = Router::new().route(
                PODS,
                post(move || async move {
                    (
                        StatusCode::FORBIDDEN,
                        Json(json!({"kind":"Status", "apiVersion":"v1",
                    "status":"Failure", "code":403, "reason":"Forbidden", "message":message})),
                    )
                }),
            );
            let error = cluster(api)
                .create(&pod("Pending", json!({})))
                .await
                .unwrap_err();
            assert_eq!(crate::room::no_room(&error).is_some(), capacity);
        }
        let api = Router::new().route(POD, get(|| async {
            Json(json!({"metadata":{"name":made().name, "uid":made().uid},
                "spec": requested(), "status":{"phase":"Pending", "conditions":[{"type":"PodScheduled",
                    "status":"False", "reason":"Unschedulable", "message":"Insufficient memory"}]}}))
        }));
        let mut k = cluster(api);
        k.patience.placement = Duration::ZERO;
        let error = k.wait_kernel(&made()).await.unwrap_err();
        assert!(crate::room::no_room(&error).unwrap().no_node);
    }

    #[tokio::test]
    async fn a_watch_and_a_diagnostic_read_cannot_follow_a_replacement() {
        let api = Router::new()
            .route(
                POD,
                get(|| async { Json(pod("Pending", json!({"waiting":{}}))) }),
            )
            .route(
                PODS,
                get(|| async {
                    let mut other = pod("Running", json!({"running":{}}));
                    other.metadata.uid = Some("replacement".into());
                    format!("{}\n", json!({"type":"MODIFIED","object":other}))
                }),
            );
        let error = cluster(api).wait_kernel(&made()).await.unwrap_err();
        assert!(error.to_string().contains("changed identity"), "{error:#}");

        for (uid, expected) in [("original", true), ("replacement", false)] {
            let api = Router::new()
                .route(
                    POD,
                    get(move || async move {
                        let mut p = terminal("Succeeded", 0, "Completed");
                        p.metadata.uid = Some(uid.into());
                        Json(p)
                    }),
                )
                .route(
                    &format!("{POD}/log"),
                    get(|| async { vec![42; 2 * LOG_BYTES as usize] }),
                );
            let log = cluster(api).kernel_log(&made()).await;
            assert_eq!(
                log.ok().map(|l| l.len()),
                expected.then_some(LOG_BYTES as usize)
            );
        }
    }

    /// Exercise kube-client's real WebSocket pump. The server sees a single stdin stream and
    /// v5 EOF, even for an input larger than the local pipe. A failed transfer cannot decide.
    #[tokio::test]
    async fn attach_delivers_the_request_and_requires_success() {
        use axum::response::IntoResponse;
        use futures::{
            SinkExt, StreamExt,
            future::{Either, ready},
        };
        use tokio_tungstenite::{
            accept_hdr_async,
            tungstenite::{
                Message,
                handshake::server::{Request, Response},
            },
        };

        for (success, replace, repin) in [
            (true, false, false),
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let (client, stream) = tokio::io::duplex(8192);
            let mut socket = Some(hyper_util::rt::TokioIo::new(client));
            let mut reads = 0;
            let api = tower::service_fn(move |request: axum::http::Request<kube::client::Body>| {
                let path = request.uri().path();
                if path == POD {
                    reads += 1;
                    let mut current = if reads <= 2 {
                        pod("Running", json!({"running":{}}))
                    } else {
                        terminal("Failed", 1, "Error")
                    };
                    if replace && reads > 1 {
                        current.metadata.uid = Some("replacement".into());
                    }
                    if repin && reads > 1 {
                        current.spec.as_mut().unwrap().containers[0].image = Some("other".into());
                    }
                    return Either::Left(ready(Ok(Json(current).into_response())));
                }
                if path.ends_with("/log") {
                    return Either::Left(ready(Ok("accepted".into_response())));
                }
                let io = socket.take().expect("only one attach");
                Either::Right(async move {
                    let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await?;
                    tokio::spawn(conn.with_upgrades());
                    let res = sender.send_request(request).await?;
                    Ok::<_, hyper::Error>(res.map(axum::body::Body::new))
                })
            });
            let k = KubeCluster::new(kube::Client::new(api, "test"), "test");
            let input = vec![b'x'; 200_000];
            let peer = async {
                let mut ws = accept_hdr_async(stream, |req: &Request, mut res: Response| {
                    assert_eq!(req.uri().path(), format!("{POD}/attach"));
                    let query = req.uri().query().unwrap();
                    assert!(query.contains("container=kernel") && query.contains("stdin=true"));
                    assert!(!query.contains("tty=true") && !query.contains("stdout=true"));
                    res.headers_mut().insert(
                        "sec-websocket-protocol",
                        "v5.channel.k8s.io".parse().unwrap(),
                    );
                    Ok(res)
                })
                .await
                .unwrap();
                if replace || repin {
                    // Send no private bytes after replacement or a same-UID image change.
                    assert!(!matches!(ws.next().await, Some(Ok(Message::Binary(_)))));
                    return;
                }
                let mut bytes = Vec::new();
                loop {
                    let frame = ws.next().await.unwrap().unwrap().into_data();
                    if frame.as_ref() == [255, 0] {
                        break;
                    }
                    assert_eq!(frame[0], 0);
                    bytes.extend_from_slice(&frame[1..]);
                }
                assert_eq!(bytes, input);
                let mut reply = vec![3];
                let status = if success { "Success" } else { "Failure" };
                reply.extend(serde_json::to_vec(&json!({"status":status})).unwrap());
                ws.send(Message::binary(reply)).await.unwrap();
            };
            let pod = made();
            let send = k.run(&pod, &input, Duration::from_secs(5));
            let (result, ()) = timeout(Duration::from_secs(6), async { tokio::join!(send, peer) })
                .await
                .unwrap();
            if replace {
                assert!(result.unwrap_err().to_string().contains("changed identity"));
            } else if repin {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("changed execution")
                );
            } else if success {
                let end = result.unwrap();
                assert_eq!(end.log, b"accepted");
                assert_eq!(end.exit_code, Some(1), "only pod status decides");
            } else {
                assert!(result.unwrap_err().to_string().contains("attach failed"));
            }
        }
    }
}
