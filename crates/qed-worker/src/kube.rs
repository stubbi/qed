//! Running steps as Kubernetes pods.
//!
//! The worker starts one orchestrator pod per run (`qed-worker execute`), which mounts the run's
//! volume at `/work` and runs the pipeline; every untrusted step is a pod of its own on the same
//! node, made here: the verify image, RuntimeClass `gvisor-qed`, user 65534, no privilege, no
//! capabilities, a read-only root, no service account token, its slice of the run's volume (read
//! only unless the step writes there), a network only for the fetch step, a deadline. The label
//! `qed.so/step` (`fetch`, `build` or `replay`) is what stubbi/cloud's admission and network
//! policies key on. The pod's exit code, read from the API server, is the step's exit code. See
//! `docs/operations.md`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use futures::{AsyncBufReadExt, TryStreamExt};
use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, DeleteParams, LogParams, PostParams};
use qed_verify::local::{Command, Outcome, Stage};
use qed_verify::pipeline::Executor;
use serde_json::json;

use crate::config::Config;

pub struct KubeExecutor {
    client: kube::Client,
    pub settings: PodSettings,
}

#[derive(Debug, Clone)]
pub struct PodSettings {
    pub namespace: String,
    pub image: String,
    pub runtime_class: String,
    /// The node of the orchestrator pod: step pods go to the same node, where the run's volume is.
    pub node: Option<String>,
    /// The run's PersistentVolumeClaim, mounted at `work_root`.
    pub claim: String,
    pub work_root: PathBuf,
    pub memory_limit: String,
    pub cpu_request: String,
}

impl KubeExecutor {
    pub async fn new(config: &Config) -> anyhow::Result<KubeExecutor> {
        anyhow::ensure!(
            !config.verify_image.is_empty(),
            "QED_VERIFY_IMAGE must name the verify image by digest"
        );
        let client = kube::Client::try_default().await?;
        Ok(KubeExecutor {
            client,
            settings: PodSettings {
                namespace: config.namespace.clone(),
                image: config.verify_image.clone(),
                runtime_class: config.runtime_class.clone(),
                node: std::env::var("NODE_NAME").ok(),
                claim: std::env::var("QED_WORK_CLAIM").unwrap_or_default(),
                work_root: config.work_root.clone(),
                memory_limit: std::env::var("QED_STEP_MEMORY").unwrap_or_else(|_| "14Gi".into()),
                cpu_request: std::env::var("QED_STEP_CPU").unwrap_or_else(|_| "1".into()),
            },
        })
    }
}

/// The pod for one step.
pub fn pod_spec(s: &PodSettings, name: &str, cmd: &Command) -> anyhow::Result<Pod> {
    let mut mounts = Vec::new();
    let rel = |p: &Path| -> Option<String> {
        p.strip_prefix(&s.work_root)
            .ok()
            .map(|r| r.display().to_string())
    };
    let mut seen = std::collections::BTreeSet::new();
    for (p, ro) in cmd
        .rw
        .iter()
        .map(|p| (p, false))
        .chain(cmd.ro.iter().map(|p| (p, true)))
    {
        if let Some(sub) = rel(p)
            && seen.insert(p.clone())
        {
            mounts.push(json!({"name": "work", "mountPath": p.display().to_string(), "subPath": sub, "readOnly": ro}));
        }
    }
    let mut argv = cmd.argv.clone();
    if let Some(out) = &cmd.stdout_to {
        let mut wrapped = vec![
            "/bin/sh".to_string(),
            "-c".into(),
            "out=$1; shift; exec \"$@\" > \"$out\"".into(),
            "step".into(),
            out.display().to_string(),
        ];
        wrapped.extend(argv);
        argv = wrapped;
        if let Some(dir) = out.parent()
            && let Some(sub) = rel(dir)
            && seen.insert(dir.to_path_buf())
        {
            mounts.push(json!({"name": "work", "mountPath": dir.display().to_string(), "subPath": sub, "readOnly": false}));
        }
    }
    mounts.push(json!({"name": "tmp", "mountPath": "/tmp"}));
    let env: Vec<serde_json::Value> = cmd
        .env
        .iter()
        .map(|(k, v)| json!({"name": k, "value": v}))
        .collect();
    // Only a step with network is `fetch`: that label is what lets a pod reach the git hosts.
    let step = match (cmd.network, cmd.stage) {
        (true, _) => "fetch",
        (false, Stage::Build) => "build",
        (false, _) => "replay",
    };
    let mut spec = json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": name, "namespace": s.namespace,
            "labels": {"app.kubernetes.io/name": "qed-verify-step", "qed.so/step": step}},
        "spec": {
            "restartPolicy": "Never",
            "runtimeClassName": s.runtime_class,
            "automountServiceAccountToken": false,
            "enableServiceLinks": false,
            "activeDeadlineSeconds": cmd.timeout.as_secs().max(60),
            "terminationGracePeriodSeconds": 5,
            "securityContext": {"runAsUser": 65534, "runAsGroup": 65534, "runAsNonRoot": true, "fsGroup": 65534,
                "seccompProfile": {"type": "RuntimeDefault"}},
            "containers": [{
                "name": "step",
                "image": s.image,
                "imagePullPolicy": "IfNotPresent",
                "command": argv,
                "workingDir": cmd.cwd.display().to_string(),
                "env": env,
                "resources": {"requests": {"cpu": s.cpu_request, "memory": "2Gi", "ephemeral-storage": "1Gi"},
                              "limits": {"memory": s.memory_limit, "ephemeral-storage": "8Gi"}},
                "securityContext": {"allowPrivilegeEscalation": false, "readOnlyRootFilesystem": true, "privileged": false,
                    "capabilities": {"drop": ["ALL"]}},
                "volumeMounts": mounts,
            }],
            "volumes": [
                {"name": "work", "persistentVolumeClaim": {"claimName": s.claim}},
                {"name": "tmp", "emptyDir": {"sizeLimit": "4Gi"}},
            ],
        }
    });
    if let Some(node) = &s.node {
        spec["spec"]["nodeName"] = json!(node);
    }
    Ok(serde_json::from_value(spec)?)
}

/// The step's outcome from a finished pod's status.
pub fn outcome_of(pod: &Pod, wall_ms: u64) -> Outcome {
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
                timed_out: deadline,
                wall_ms,
                ..Default::default()
            }
        }
        None => Outcome {
            timed_out: deadline,
            wall_ms,
            sandbox_error: if deadline {
                None
            } else {
                Some("the pod ended without a container status".into())
            },
            ..Default::default()
        },
    }
}

#[async_trait]
impl Executor for KubeExecutor {
    async fn run(
        &self,
        cmd: Command,
        log: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    ) -> anyhow::Result<Outcome> {
        let pods: Api<Pod> = Api::namespaced(self.client.clone(), &self.settings.namespace);
        let name = format!("qed-step-{}", uuid::Uuid::new_v4().simple());
        let pod = pod_spec(&self.settings, &name, &cmd)?;
        let started = std::time::Instant::now();
        pods.create(&PostParams::default(), &pod).await?;
        let deadline = started + cmd.timeout + Duration::from_secs(300);
        // Wait until the container runs (or already ended), then follow its log to the end.
        loop {
            let p = pods.get(&name).await?;
            let phase = p
                .status
                .as_ref()
                .and_then(|s| s.phase.clone())
                .unwrap_or_default();
            if phase != "Pending" {
                break;
            }
            if std::time::Instant::now() > deadline {
                let _ = pods.delete(&name, &DeleteParams::default()).await;
                anyhow::bail!("the step pod stayed pending");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let lp = LogParams {
            follow: true,
            ..Default::default()
        };
        if let Ok(stream) = pods.log_stream(&name, &lp).await {
            let mut lines = stream.lines();
            while let Ok(Some(line)) = lines.try_next().await {
                let _ = log.send(format!("{line}\n").into_bytes());
            }
        }
        let final_pod = loop {
            let p = pods.get(&name).await?;
            let phase = p
                .status
                .as_ref()
                .and_then(|s| s.phase.clone())
                .unwrap_or_default();
            if phase == "Succeeded" || phase == "Failed" {
                break p;
            }
            if std::time::Instant::now() > deadline {
                let _ = pods.delete(&name, &DeleteParams::default()).await;
                anyhow::bail!("the step pod did not finish");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        };
        let out = outcome_of(&final_pod, started.elapsed().as_millis() as u64);
        let _ = pods.delete(&name, &DeleteParams::default()).await;
        Ok(out)
    }

    fn sandbox(&self) -> String {
        format!("pod:{}", self.settings.runtime_class)
    }

    fn image(&self) -> String {
        self.settings.image.clone()
    }

    fn host(&self) -> String {
        self.settings
            .node
            .clone()
            .unwrap_or_else(|| "kubernetes".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> PodSettings {
        PodSettings {
            namespace: "qed-verify".into(),
            image: "ghcr.io/stubbi/qed-verify@sha256:00".into(),
            runtime_class: "gvisor-qed".into(),
            node: Some("node-1".into()),
            claim: "run-1".into(),
            work_root: PathBuf::from("/work"),
            memory_limit: "14Gi".into(),
            cpu_request: "1".into(),
        }
    }

    #[test]
    fn a_step_pod_is_locked_down() {
        let cmd = Command {
            argv: vec![
                "/opt/lean/bin/lean".into(),
                "-o".into(),
                "/work/build/solution/out.olean".into(),
            ],
            env: vec![("LEAN_PATH".into(), "/work/sealed/challenge".into())],
            cwd: PathBuf::from("/work/build/solution"),
            ro: vec![
                PathBuf::from("/work/sealed/challenge"),
                PathBuf::from("/opt/lean"),
            ],
            rw: vec![PathBuf::from("/work/build/solution")],
            stdout_to: None,
            network: false,
            timeout: Duration::from_secs(1800),
            max_file_bytes: 0,
            stage: Stage::Build,
        };
        let p = serde_json::to_value(pod_spec(&settings(), "qed-step-x", &cmd).unwrap()).unwrap();
        let c = &p["spec"]["containers"][0];
        assert_eq!(p["spec"]["runtimeClassName"], "gvisor-qed");
        assert_eq!(p["spec"]["automountServiceAccountToken"], false);
        assert_eq!(p["spec"]["securityContext"]["runAsUser"], 65534);
        assert_eq!(c["securityContext"]["readOnlyRootFilesystem"], true);
        assert_eq!(c["securityContext"]["allowPrivilegeEscalation"], false);
        assert_eq!(c["securityContext"]["capabilities"]["drop"][0], "ALL");
        assert_eq!(p["metadata"]["labels"]["qed.so/step"], "build");
        assert_eq!(p["spec"]["nodeName"], "node-1");
        let mounts = c["volumeMounts"].as_array().unwrap();
        let sealed = mounts
            .iter()
            .find(|m| m["mountPath"] == "/work/sealed/challenge")
            .unwrap();
        assert_eq!(
            (sealed["subPath"].as_str(), sealed["readOnly"].as_bool()),
            (Some("sealed/challenge"), Some(true))
        );
        let rw = mounts
            .iter()
            .find(|m| m["mountPath"] == "/work/build/solution")
            .unwrap();
        assert_eq!(rw["readOnly"], false);
        assert!(
            !mounts.iter().any(|m| m["mountPath"] == "/opt/lean"),
            "image paths are not mounted"
        );
    }

    #[test]
    fn a_fetch_pod_gets_the_fetch_network_and_stdout_goes_to_its_file() {
        let cmd = Command {
            argv: vec!["qed-export".into(), "M".into()],
            cwd: PathBuf::from("/tmp"),
            stdout_to: Some(PathBuf::from("/work/exports/x.ndjson")),
            network: true,
            timeout: Duration::from_secs(10),
            ..Default::default()
        };
        let p = serde_json::to_value(pod_spec(&settings(), "s", &cmd).unwrap()).unwrap();
        assert_eq!(p["metadata"]["labels"]["qed.so/step"], "fetch");
        let replay = Command {
            network: false,
            stage: Stage::Replay,
            ..cmd
        };
        let p = serde_json::to_value(pod_spec(&settings(), "s", &replay).unwrap()).unwrap();
        assert_eq!(p["metadata"]["labels"]["qed.so/step"], "replay");
        assert_eq!(p["spec"]["containers"][0]["command"][0], "/bin/sh");
        assert_eq!(p["spec"]["activeDeadlineSeconds"], 60);
    }

    #[test]
    fn exit_codes_signals_and_deadlines_from_the_status() {
        let pod: Pod = serde_json::from_value(json!({"status": {"phase": "Failed", "containerStatuses": [
            {"name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "", "state": {"terminated": {"exitCode": 1}}}]}}))
        .unwrap();
        assert_eq!(outcome_of(&pod, 5).exit_code, Some(1));
        let oom: Pod = serde_json::from_value(json!({"status": {"phase": "Failed", "containerStatuses": [
            {"name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "", "state": {"terminated": {"exitCode": 137, "reason": "OOMKilled"}}}]}}))
        .unwrap();
        let o = outcome_of(&oom, 5);
        assert_eq!((o.exit_code, o.signal), (None, Some(9)));
        let late: Pod = serde_json::from_value(
            json!({"status": {"phase": "Failed", "reason": "DeadlineExceeded"}}),
        )
        .unwrap();
        assert!(outcome_of(&late, 5).timed_out);
    }
}
