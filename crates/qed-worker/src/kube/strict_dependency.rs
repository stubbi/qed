//! Exact, selected-only dependency-pilot Job and Pod readback. No scheduling or verdict authority
//! follows from a partial list, a mismatched spec, or an unqualified runtime image identity.

use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use anyhow::{Context as _, ensure};
use axum::http::Request;
use futures::AsyncReadExt;
use k8s_openapi::api::{batch::v1::Job, core::v1::Pod};
use qed_verify::{local::Outcome, telemetry::StrictDependencyReadback};
use serde_json::{Value, json};

pub(super) const LABEL: &str = "qed.so/strict-dependency-readback";
const MAX_JOB_BYTES: u64 = 256 << 10;
const MAX_LIST_BYTES: u64 = 2 << 20;
const MAX_PODS: usize = 64;
const READ_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) fn selected(job: &Job) -> bool {
    job.metadata
        .labels
        .as_ref()
        .and_then(|l| l.get(LABEL))
        .is_some_and(|v| v == "required")
}

fn digest(v: &Value) -> anyhow::Result<String> {
    Ok(qed_core::canonical::sha256_of(v)?)
}

fn remove_if(v: &mut Value, key: &str, default: &Value) {
    if let Some(o) = v.as_object_mut()
        && o.get(key) == Some(default)
    {
        o.remove(key);
    }
}

fn remove_empty(v: &mut Value, keys: &[&str]) {
    for key in keys {
        remove_if(v, key, &json!([]));
    }
}

// Only known equivalent default forms from the pinned QED namespace and v1.33 schema are
// erased. Compare all remaining fields, including fields not represented by our typed models.
fn normalize_resources(c: &mut Value) -> anyhow::Result<()> {
    let resources = c
        .get_mut("resources")
        .context("container resources missing")?;
    for kind in ["requests", "limits"] {
        let map = resources
            .get_mut(kind)
            .and_then(Value::as_object_mut)
            .context("container resource map missing")?;
        for (resource, value) in map.iter_mut() {
            let s = value.as_str().context("invalid resource quantity")?;
            let canonical = match resource.as_str() {
                "cpu" => {
                    if let Some(milli) = s.strip_suffix('m') {
                        milli.parse::<u64>()?
                    } else {
                        let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
                        ensure!(
                            fraction.len() <= 3 && fraction.bytes().all(|x| x.is_ascii_digit()),
                            "unsupported CPU quantity"
                        );
                        let mut milli = whole
                            .parse::<u64>()?
                            .checked_mul(1000)
                            .context("CPU overflow")?;
                        if !fraction.is_empty() {
                            milli = milli
                                .checked_add(
                                    fraction.parse::<u64>()? * 10u64.pow(3 - fraction.len() as u32),
                                )
                                .context("CPU overflow")?;
                        }
                        milli
                    }
                }
                "memory" | "ephemeral-storage" => super::spec::bytes(s)?,
                _ => anyhow::bail!("unexpected resource in strict dependency step"),
            };
            *value = json!(canonical);
        }
    }
    Ok(())
}

/// The Pod spec without the defaults the API server adds. With `profile`, it must have the exact
/// cloud RuntimeClass, priority and offline security profile.
fn normalize_pod(mut spec: Value, actual_pod: bool, profile: bool) -> anyhow::Result<Value> {
    ensure!(spec.is_object(), "strict dependency Pod spec missing");
    // These are the exact cloud RuntimeClass, priority and offline security profile. A later
    // cluster revision with a different default needs separate qualification, never a fallback.
    ensure!(
        !profile
            || (spec["runtimeClassName"] == "gvisor-qed"
                && spec["priorityClassName"] == "qed-verify"
                && spec["restartPolicy"] == "Never"
                && spec["automountServiceAccountToken"] == false
                && spec["enableServiceLinks"] == false),
        "strict dependency Pod profile differs"
    );
    let node = spec
        .get("nodeName")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if actual_pod {
        // Pending Pods may not yet have a node. The terminal check requires it.
        if spec.get("nodeName").is_some() {
            ensure!(spec["nodeName"].is_string(), "invalid node assignment");
        }
        ensure!(
            spec["priority"] == -1 && spec["preemptionPolicy"] == "Never",
            "strict dependency Pod priority differs"
        );
        spec.as_object_mut()
            .context("Pod spec missing")?
            .remove("nodeName");
    } else {
        ensure!(
            node.is_empty(),
            "submitted strict dependency Job already names a node"
        );
        remove_if(&mut spec, "nodeName", &json!(""));
    }
    for (key, value) in [
        ("dnsPolicy", json!("ClusterFirst")),
        ("schedulerName", json!("default-scheduler")),
        ("serviceAccount", json!("default")),
        ("serviceAccountName", json!("default")),
        ("preemptionPolicy", json!("Never")),
        ("priority", json!(-1)),
        ("hostNetwork", json!(false)),
        ("hostPID", json!(false)),
        ("hostIPC", json!(false)),
        ("shareProcessNamespace", json!(false)),
    ] {
        remove_if(&mut spec, key, &value);
    }
    remove_empty(
        &mut spec,
        &[
            "initContainers",
            "ephemeralContainers",
            "imagePullSecrets",
            "hostAliases",
            "readinessGates",
            "topologySpreadConstraints",
            "schedulingGates",
            "resourceClaims",
        ],
    );
    ensure!(
        spec.get("initContainers").is_none()
            && spec.get("ephemeralContainers").is_none()
            && spec.get("serviceAccountName").is_none()
            && spec.get("serviceAccount").is_none(),
        "strict dependency Pod has an unexpected container or account"
    );
    if let Some(t) = spec.get_mut("tolerations").and_then(Value::as_array_mut) {
        // DefaultTolerationSeconds adds these two, and the namespace RuntimeClass merges the
        // same pool toleration. No other tolerated placement or network-affecting field changes.
        for x in t.iter_mut() {
            if x["operator"] == "Exists" {
                remove_if(x, "value", &json!(""));
            }
        }
        t.retain(|x| !["node.kubernetes.io/not-ready","node.kubernetes.io/unreachable"].iter().any(|k| *x == json!({"key":k,"operator":"Exists","effect":"NoExecute","tolerationSeconds":300})));
        t.sort_by_key(Value::to_string);
        t.dedup();
    }
    let sec = spec
        .get_mut("securityContext")
        .context("Pod security context missing")?;
    remove_if(sec, "supplementalGroupsPolicy", &json!("Merge"));
    let containers = spec
        .get_mut("containers")
        .and_then(Value::as_array_mut)
        .context("step container missing")?;
    ensure!(
        containers.len() == 1 && containers[0]["name"] == "step",
        "strict dependency Pod must have exactly the step container"
    );
    let c = &mut containers[0];
    for (key, value) in [
        ("terminationMessagePath", json!("/dev/termination-log")),
        ("terminationMessagePolicy", json!("File")),
        ("stdin", json!(false)),
        ("stdinOnce", json!(false)),
        ("tty", json!(false)),
    ] {
        remove_if(c, key, &value);
    }
    remove_empty(c, &["args", "envFrom", "ports", "volumeDevices"]);
    let sec = c
        .get_mut("securityContext")
        .context("container security context missing")?;
    remove_if(sec, "procMount", &json!("Default"));
    normalize_resources(c)?;
    if let Some(mounts) = c.get_mut("volumeMounts").and_then(Value::as_array_mut) {
        for m in mounts {
            remove_if(m, "readOnly", &json!(false));
            remove_if(m, "mountPropagation", &json!("None"));
        }
    }
    if let Some(volumes) = spec.get_mut("volumes").and_then(Value::as_array_mut) {
        for v in volumes {
            if let Some(pvc) = v.get_mut("persistentVolumeClaim") {
                remove_if(pvc, "readOnly", &json!(false));
            }
            if let Some(empty) = v.get_mut("emptyDir") {
                remove_if(empty, "medium", &json!(""));
                if let Some(size) = empty.get_mut("sizeLimit") {
                    let n = super::spec::bytes(size.as_str().context("invalid emptyDir size")?)?;
                    *size = json!(n);
                }
            }
        }
    }
    Ok(spec)
}

fn qualified_labels(
    actual: &Value,
    expected: &Value,
    name: &str,
    uid: &str,
    require_generated: bool,
    scheduled: bool,
) -> anyhow::Result<()> {
    let mut actual = actual
        .as_object()
        .context("strict dependency labels absent")?
        .clone();
    let expected = expected.as_object().context("submitted labels absent")?;
    for (key, value, required) in [
        ("batch.kubernetes.io/job-name", name, require_generated),
        ("batch.kubernetes.io/controller-uid", uid, require_generated),
        ("job-name", name, false),
        ("controller-uid", uid, false),
    ] {
        let got = actual.remove(key);
        ensure!(
            (!required || got.is_some()) && got.is_none_or(|v| v == value),
            "strict dependency generated labels differ"
        );
    }
    if scheduled {
        // The API adds these node topology labels at binding. They are not QED network labels.
        for key in [
            "topology.kubernetes.io/region",
            "topology.kubernetes.io/zone",
        ] {
            if let Some(v) = actual.remove(key) {
                ensure!(
                    v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 63),
                    "strict dependency topology label differs"
                );
            }
        }
    }
    ensure!(&actual == expected, "strict dependency labels differ");
    Ok(())
}

fn absent_or_empty(v: &Value, key: &str) -> bool {
    v.get(key).is_none_or(|x| {
        x.is_null()
            || x.as_object().is_some_and(|o| o.is_empty())
            || x.as_array().is_some_and(|a| a.is_empty())
    })
}

/// The Job spec without the defaults the API server adds, its generated selector and labels; its
/// template's labels must be `expected_labels`. `admitted` for a Job as the API server stores it.
/// With `profile`, its Pod must have the exact cloud profile ([`normalize_pod`]).
pub(super) fn normalize_job(
    mut spec: Value,
    name: &str,
    uid: &str,
    expected_labels: &Value,
    admitted: bool,
    profile: bool,
) -> anyhow::Result<Value> {
    ensure!(spec.is_object(), "strict dependency Job spec missing");
    if admitted {
        let selector = spec
            .get("selector")
            .context("strict dependency controller selector missing")?;
        ensure!(
            selector["matchLabels"] == json!({"batch.kubernetes.io/controller-uid":uid})
                && absent_or_empty(selector, "matchExpressions")
                && selector.as_object().is_some_and(|o| o
                    .keys()
                    .all(|k| matches!(k.as_str(), "matchLabels" | "matchExpressions"))),
            "strict dependency Job selector differs"
        );
        spec.as_object_mut()
            .context("Job spec missing")?
            .remove("selector");
    } else {
        ensure!(
            spec.get("selector").is_none(),
            "strict dependency Job selector must be generated"
        );
    }
    for (key, value) in [
        ("parallelism", json!(1)),
        ("completions", json!(1)),
        ("completionMode", json!("NonIndexed")),
        ("suspend", json!(false)),
        ("manualSelector", json!(false)),
        ("podReplacementPolicy", json!("TerminatingOrFailed")),
        ("managedBy", json!("kubernetes.io/job-controller")),
    ] {
        remove_if(&mut spec, key, &value);
    }
    let template = spec.get_mut("template").context("Job template missing")?;
    let metadata = template
        .get_mut("metadata")
        .context("Job template metadata missing")?;
    qualified_labels(
        &metadata["labels"],
        expected_labels,
        name,
        uid,
        admitted,
        false,
    )?;
    let m = metadata
        .as_object_mut()
        .context("invalid template metadata")?;
    m.remove("labels");
    if m.get("creationTimestamp").is_some_and(Value::is_null) {
        m.remove("creationTimestamp");
    }
    if m.get("annotations")
        .is_some_and(|a| a.as_object().is_some_and(|o| o.is_empty()))
    {
        m.remove("annotations");
    }
    ensure!(
        m.is_empty(),
        "unexpected strict dependency Job template metadata"
    );
    let pod = template
        .get_mut("spec")
        .context("Job template Pod spec missing")?;
    *pod = normalize_pod(std::mem::take(pod), false, profile)?;
    Ok(spec)
}

pub(super) struct Readback {
    name: String,
    namespace: String,
    uid: String,
    labels: Value,
    expected: Value,
    submitted_sha: String,
    admitted_sha: String,
    expected_pod: Value,
    image: String,
    pod: Option<(String, String)>,
    last_job_sha: Option<String>,
    last_pod_sha: Option<String>,
    last_pod_labels_sha: Option<String>,
    pub(super) terminal: Option<StrictDependencyReadback>,
    pub(super) node: Option<String>,
}

impl Readback {
    pub(super) fn new(sent: &Job, created: &Job) -> anyhow::Result<Self> {
        let name = sent
            .metadata
            .name
            .clone()
            .context("strict Job name missing")?;
        let namespace = sent
            .metadata
            .namespace
            .clone()
            .context("strict Job namespace missing")?;
        ensure!(
            namespace == "qed-verify"
                && !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "strict Job namespace or name differs"
        );
        let uid = created
            .metadata
            .uid
            .clone()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .context("strict Job UID missing")?;
        let sent = serde_json::to_value(sent)?;
        let created = serde_json::to_value(created)?;
        let labels = sent["metadata"]["labels"].clone();
        ensure!(
            labels[LABEL] == "required"
                && matches!(labels["qed.so/step"].as_str(), Some("build" | "replay"))
                && labels["qed.so/run"].as_str().is_some_and(|s| !s.is_empty()),
            "strict dependency Job selection differs"
        );
        let image = sent["spec"]["template"]["spec"]["containers"][0]["image"]
            .as_str()
            .context("strict image missing")?
            .to_string();
        ensure!(
            StrictDependencyReadback::pinned_digest(&image).is_some(),
            "strict verifier image is not pinned"
        );
        let expected = normalize_job(sent["spec"].clone(), &name, &uid, &labels, false, true)?;
        let expected_pod = expected["template"]["spec"].clone();
        let mut r = Self {
            name,
            namespace,
            uid,
            labels,
            expected,
            submitted_sha: digest(&sent["spec"])?,
            admitted_sha: digest(&created["spec"])?,
            expected_pod,
            image,
            pod: None,
            last_job_sha: None,
            last_pod_sha: None,
            last_pod_labels_sha: None,
            terminal: None,
            node: None,
        };
        r.check_job(&created)?;
        Ok(r)
    }

    fn check_job(&mut self, raw: &Value) -> anyhow::Result<Job> {
        let m = &raw["metadata"];
        ensure!(
            raw["apiVersion"] == "batch/v1"
                && raw["kind"] == "Job"
                && m["name"] == self.name
                && m["namespace"] == self.namespace
                && m["uid"] == self.uid
                && absent_or_empty(m, "deletionTimestamp")
                && absent_or_empty(m, "ownerReferences")
                && absent_or_empty(m, "annotations"),
            "strict dependency Job identity changed"
        );
        qualified_labels(
            &m["labels"],
            &self.labels,
            &self.name,
            &self.uid,
            false,
            false,
        )?;
        ensure!(
            normalize_job(
                raw["spec"].clone(),
                &self.name,
                &self.uid,
                &self.labels,
                true,
                true
            )? == self.expected,
            "strict dependency admitted Job spec differs"
        );
        self.last_job_sha = Some(digest(&raw["spec"])?);
        serde_json::from_value(raw.clone()).context("strict Job shape differs")
    }

    fn relevant(&self, raw: &Value) -> bool {
        let m = &raw["metadata"];
        m["ownerReferences"].as_array().is_some_and(|a| {
            a.iter()
                .any(|o| o["uid"] == self.uid || (o["kind"] == "Job" && o["name"] == self.name))
        }) || ["batch.kubernetes.io/job-name", "job-name"]
            .iter()
            .any(|k| m["labels"][k] == self.name)
            || ["batch.kubernetes.io/controller-uid", "controller-uid"]
                .iter()
                .any(|k| m["labels"][k] == self.uid)
    }

    fn check_pod(&mut self, raw: &Value) -> anyhow::Result<Pod> {
        let m = &raw["metadata"];
        ensure!(
            raw.get("apiVersion").is_none_or(|v| v == "v1")
                && raw.get("kind").is_none_or(|v| v == "Pod"),
            "strict dependency Pod type differs"
        );
        let name = m["name"]
            .as_str()
            .filter(|x| !x.is_empty())
            .context("strict Pod name missing")?;
        let uid = m["uid"]
            .as_str()
            .filter(|x| !x.is_empty() && *x != self.uid)
            .context("strict Pod UID missing")?;
        ensure!(
            m["namespace"] == self.namespace
                && absent_or_empty(m, "deletionTimestamp")
                && absent_or_empty(m, "annotations"),
            "strict dependency Pod identity or annotations differ"
        );
        qualified_labels(
            &m["labels"],
            &self.labels,
            &self.name,
            &self.uid,
            true,
            raw["spec"]["nodeName"]
                .as_str()
                .is_some_and(|n| !n.is_empty()),
        )?;
        let owners = m["ownerReferences"]
            .as_array()
            .context("strict Pod owner missing")?;
        ensure!(
            owners.len() == 1
                && owners[0]["apiVersion"] == "batch/v1"
                && owners[0]["kind"] == "Job"
                && owners[0]["name"] == self.name
                && owners[0]["uid"] == self.uid
                && owners[0]["controller"] == true,
            "strict dependency Pod owner differs"
        );
        ensure!(
            normalize_pod(raw["spec"].clone(), true, true)? == self.expected_pod,
            "strict dependency actual Pod spec differs"
        );
        let identity = (name.to_string(), uid.to_string());
        ensure!(
            self.pod.as_ref().is_none_or(|old| *old == identity),
            "strict dependency Pod was replaced"
        );
        self.pod = Some(identity);
        self.last_pod_sha = Some(digest(&raw["spec"])?);
        self.last_pod_labels_sha = Some(digest(&m["labels"])?);
        serde_json::from_value(raw.clone()).context("strict Pod shape differs")
    }

    fn list(&mut self, raw: &Value) -> anyhow::Result<Option<Pod>> {
        let m = &raw["metadata"];
        let items = raw["items"]
            .as_array()
            .context("strict Pod list items missing")?;
        ensure!(
            raw["apiVersion"] == "v1"
                && raw["kind"] == "PodList"
                && m["resourceVersion"].as_str().is_some_and(|x| !x.is_empty())
                && m.get("continue").is_none_or(|x| x.is_null() || x == "")
                && m.get("remainingItemCount")
                    .is_none_or(|x| x.is_null() || x == 0)
                && items.len() <= MAX_PODS,
            "strict dependency Pod list is not complete"
        );
        let mut names = BTreeSet::new();
        let mut uids = BTreeSet::new();
        let mut relevant = None;
        for p in items {
            let m = &p["metadata"];
            ensure!(
                m["namespace"] == self.namespace
                    && m["name"]
                        .as_str()
                        .is_some_and(|x| !x.is_empty() && names.insert(x))
                    && m["uid"]
                        .as_str()
                        .is_some_and(|x| !x.is_empty() && x != self.uid && uids.insert(x)),
                "strict dependency Pod list has inconsistent identity"
            );
            if self.relevant(p) {
                ensure!(
                    relevant.is_none(),
                    "strict dependency Job has multiple relevant Pods"
                );
                relevant = Some(p);
            }
        }
        match relevant {
            Some(p) => self.check_pod(p).map(Some),
            None => {
                ensure!(self.pod.is_none(), "strict dependency Pod disappeared");
                Ok(None)
            }
        }
    }

    pub(super) async fn read(
        &mut self,
        client: &kube::Client,
        jobs_url: &str,
        pods_url: &str,
        deadline: Instant,
    ) -> anyhow::Result<(Job, Option<Pod>)> {
        let left = deadline.saturating_duration_since(Instant::now());
        ensure!(
            !left.is_zero(),
            "strict dependency readback deadline expired"
        );
        tokio::time::timeout(left.min(READ_TIMEOUT), async {
            let url = format!("{jobs_url}/{}", self.name);
            self.check_job(&bounded_get(client, &url, MAX_JOB_BYTES).await?)?;
            let pod = self.list(
                &bounded_get(
                    client,
                    &format!("{pods_url}?limit={MAX_PODS}"),
                    MAX_LIST_BYTES,
                )
                .await?,
            )?;
            let job = self.check_job(&bounded_get(client, &url, MAX_JOB_BYTES).await?)?;
            Ok((job, pod))
        })
        .await
        .map_err(|_| anyhow::anyhow!("strict dependency readback timed out"))?
    }

    pub(super) fn finish(&mut self, pod: &Pod, outcome: &Outcome) -> anyhow::Result<()> {
        let (name, uid) = self.pod.as_ref().context("strict terminal Pod absent")?;
        ensure!(
            pod.metadata.name.as_ref() == Some(name) && pod.metadata.uid.as_ref() == Some(uid),
            "strict terminal Pod identity differs"
        );
        let status = pod
            .status
            .as_ref()
            .context("strict terminal status missing")?;
        let phase = status
            .phase
            .as_deref()
            .context("strict terminal phase missing")?;
        let containers = status
            .container_statuses
            .as_ref()
            .context("strict terminal container absent")?;
        ensure!(
            matches!(phase, "Succeeded" | "Failed")
                && containers.len() == 1
                && containers[0].name == "step"
                && containers[0].restart_count == 0
                && status
                    .init_container_statuses
                    .as_ref()
                    .is_none_or(Vec::is_empty)
                && status
                    .ephemeral_container_statuses
                    .as_ref()
                    .is_none_or(Vec::is_empty),
            "strict terminal container identity differs"
        );
        let c = &containers[0];
        let state = c
            .state
            .as_ref()
            .context("strict terminal container state absent")?;
        let t = state
            .terminated
            .as_ref()
            .context("strict terminal container exit absent")?;
        let container_id = c
            .container_id
            .as_deref()
            .filter(|id| !id.is_empty() && id.len() <= 512)
            .context("strict terminal container ID absent")?;
        ensure!(
            state.running.is_none()
                && state.waiting.is_none()
                && t.container_id.as_deref() == Some(container_id)
                && c.last_state.as_ref().is_none_or(|s| s.running.is_none()
                    && s.waiting.is_none()
                    && s.terminated.is_none()),
            "strict terminal invocation identity differs"
        );
        ensure!(
            !c.image.is_empty()
                && c.image.len() <= 512
                && c.image_id.len() <= 512
                && StrictDependencyReadback::image_matches(&self.image, &c.image_id),
            "strict runtime image identity differs from the pinned image"
        );
        ensure!(
            phase != "Succeeded" || (t.exit_code == 0 && t.signal.is_none_or(|s| s == 0)),
            "strict terminal success disagrees with container exit"
        );
        ensure!(
            phase != "Failed"
                || t.exit_code != 0
                || t.signal.is_some_and(|s| s != 0)
                || outcome.timed_out,
            "strict terminal failure disagrees with container exit"
        );
        self.node = pod
            .spec
            .as_ref()
            .and_then(|s| s.node_name.clone())
            .filter(|s| !s.is_empty());
        ensure!(
            self.node.is_some(),
            "strict terminal Pod was never assigned"
        );
        self.terminal = Some(StrictDependencyReadback {
            schema: StrictDependencyReadback::SCHEMA.into(),
            submitted_job_spec_sha256: self.submitted_sha.clone(),
            admitted_job_spec_sha256: self.admitted_sha.clone(),
            final_job_spec_sha256: self
                .last_job_sha
                .clone()
                .context("strict Job digest missing")?,
            pod_spec_sha256: self
                .last_pod_sha
                .clone()
                .context("strict Pod digest missing")?,
            pod_labels_sha256: self
                .last_pod_labels_sha
                .clone()
                .context("strict Pod label digest missing")?,
            job_uid_sha256: qed_core::sha256_hex(self.uid.as_bytes()),
            pod_uid_sha256: qed_core::sha256_hex(uid.as_bytes()),
            terminal_status_sha256: digest(&serde_json::to_value(c)?)?,
            image: self.image.clone(),
            image_id: c.image_id.clone(),
            exit_code: outcome.exit_code,
            signal: outcome.signal,
        });
        Ok(())
    }
}

async fn bounded_get(client: &kube::Client, url: &str, cap: u64) -> anyhow::Result<Value> {
    let req = Request::get(url).body(Vec::new())?;
    let mut reader = client
        .request_stream(req)
        .await
        .map_err(|_| anyhow::anyhow!("strict dependency API read failed"))?
        .take(cap + 1);
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).await?;
    ensure!(
        bytes.len() as u64 <= cap,
        "strict dependency API body exceeds its bound"
    );
    serde_json::from_slice(&bytes).context("strict dependency API returned an invalid shape")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kube::{
        cluster::{Cluster, KubeCluster},
        spec,
    };
    use axum::{
        Json, Router,
        http::Uri,
        routing::{get, post},
    };
    use qed_verify::local::{Command, Stage};
    fn fixture() -> (Job, Value, Value) {
        let dir = std::path::PathBuf::from("/var/lib/qed/work/qed-run-1");
        let mut s = spec::test_settings(dir.parent().unwrap());
        let digest = "a".repeat(64);
        s.image = format!("ghcr.io/stubbi/qed-verify:main-20261208140100-84663aa@sha256:{digest}");
        let image_id = format!("ghcr.io/stubbi/qed-verify@sha256:{digest}");
        let cmd = Command {
            argv: vec!["/opt/lean/bin/lean".into(), "--version".into()],
            env: vec![("LEAN_PATH".into(), "/opt/lean/lib/lean".into())],
            cwd: dir.join("build"),
            ro: vec![dir.join("sealed/challenge")],
            rw: vec![dir.join("build")],
            timeout: Duration::from_secs(60),
            stage: Stage::Build,
            strict_dependency_readback: true,
            ..Default::default()
        };
        let sent = spec::step_job(&s, "qed-x-001-step", "1", "run-claim", &dir, 1, &cmd).unwrap();
        let mut created = serde_json::to_value(&sent).unwrap();
        created["metadata"]["uid"] = json!("job-uid");
        created["spec"]["selector"] =
            json!({"matchLabels":{"batch.kubernetes.io/controller-uid":"job-uid"}});
        created["spec"]["parallelism"] = json!(1);
        created["spec"]["completions"] = json!(1);
        created["spec"]["completionMode"] = json!("NonIndexed");
        created["spec"]["suspend"] = json!(false);
        created["spec"]["podReplacementPolicy"] = json!("TerminatingOrFailed");
        for (key, value) in [
            ("batch.kubernetes.io/job-name", "qed-x-001-step"),
            ("batch.kubernetes.io/controller-uid", "job-uid"),
            ("job-name", "qed-x-001-step"),
            ("controller-uid", "job-uid"),
        ] {
            created["spec"]["template"]["metadata"]["labels"][key] = json!(value);
        }
        let mut pod = json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":"qed-x-001-step-pod","namespace":"qed-verify","uid":"pod-uid","labels":created["spec"]["template"]["metadata"]["labels"],"ownerReferences":[{"apiVersion":"batch/v1","kind":"Job","name":"qed-x-001-step","uid":"job-uid","controller":true,"blockOwnerDeletion":true}]},"spec":created["spec"]["template"]["spec"],"status":{"phase":"Succeeded","containerStatuses":[{"name":"step","image":"sha256:config-id","imageID":image_id,"containerID":"containerd://instance","ready":false,"restartCount":0,"state":{"terminated":{"exitCode":0,"containerID":"containerd://instance"}}}]}});
        pod["spec"]["nodeName"] = json!("node-a");
        pod["metadata"]["labels"]["topology.kubernetes.io/zone"] = json!("zone-a");
        pod["metadata"]["labels"]["topology.kubernetes.io/region"] = json!("region-a");
        pod["spec"]["priority"] = json!(-1);
        pod["spec"]["preemptionPolicy"] = json!("Never");
        pod["spec"]["serviceAccountName"] = json!("default");
        pod["spec"]["dnsPolicy"] = json!("ClusterFirst");
        pod["spec"]["schedulerName"] = json!("default-scheduler");
        pod["spec"]["containers"][0]["terminationMessagePath"] = json!("/dev/termination-log");
        pod["spec"]["containers"][0]["terminationMessagePolicy"] = json!("File");
        pod["spec"]["containers"][0]["resources"]["requests"]["cpu"] = json!("1000m");
        pod["spec"]["tolerations"].as_array_mut().unwrap().push(json!({"key":"node.kubernetes.io/not-ready","operator":"Exists","effect":"NoExecute","tolerationSeconds":300}));
        (sent, created, pod)
    }
    fn list(pods: Vec<Value>) -> Value {
        json!({"apiVersion":"v1","kind":"PodList","metadata":{"resourceVersion":"123"},"items":pods})
    }
    #[test]
    fn strict_release_tag_and_untagged_image_id_bind_same_digest() {
        let pin = "b157ff59e33cdc3df49a4d8fe66bf75f4edb15123048b8ecc427baa2962000dc";
        let tagged = format!("ghcr.io/stubbi/qed-verify:main-20261208140100-84663aa@sha256:{pin}");
        let runtime = format!("ghcr.io/stubbi/qed-verify@sha256:{pin}");
        assert!(StrictDependencyReadback::image_matches(&tagged, &runtime));
        assert!(StrictDependencyReadback::image_matches(&runtime, &runtime));
        assert!(StrictDependencyReadback::image_matches(
            &tagged,
            &format!("docker-pullable://{runtime}")
        ));
        for other in [
            format!("ghcr.io/stubbi/qed-web@sha256:{pin}"),
            format!("ghcr.io/stubbi/qed-verify:latest@sha256:{pin}"),
            format!(
                "ghcr.io/stubbi/qed-verify:main-20261208140100-84663aa@sha256:{}",
                "f".repeat(64)
            ),
        ] {
            assert!(!StrictDependencyReadback::image_matches(&tagged, &other));
            assert!(!StrictDependencyReadback::image_matches(&other, &runtime));
        }
    }

    #[test]
    fn strict_exact_owned_job_and_terminal_pod_match() {
        let (sent, created, pod) = fixture();
        let mut r =
            Readback::new(&sent, &serde_json::from_value(created.clone()).unwrap()).unwrap();
        r.check_job(&created).unwrap();
        let pod = r.list(&list(vec![pod])).unwrap().unwrap();
        let o = crate::kube::cluster::outcome_of(&pod, 100, true);
        r.finish(&pod, &o).unwrap();
        assert!(
            r.terminal
                .as_ref()
                .unwrap()
                .matches(&r.image, Some(0), None)
        );
        assert_eq!(r.node.as_deref(), Some("node-a"));
    }
    #[test]
    fn strict_missing_or_changed_identity_never_supplies_a_result() {
        let (sent, created, pod) = fixture();
        let mut bad = created.clone();
        bad["spec"]["template"]["spec"]["containers"][0]["workingDir"] = json!("/tmp/other");
        assert!(Readback::new(&sent, &serde_json::from_value(bad).unwrap()).is_err());
        let make =
            || Readback::new(&sent, &serde_json::from_value(created.clone()).unwrap()).unwrap();
        let mut r = make();
        let mut bad = pod.clone();
        bad["metadata"]["ownerReferences"][0]["uid"] = json!("other-job");
        assert!(r.list(&list(vec![bad])).is_err());
        let mut r = make();
        let mut incomplete = list(vec![pod.clone()]);
        incomplete["metadata"]["continue"] = json!("next");
        assert!(r.list(&incomplete).is_err());
        let mut r = make();
        let mut bad = pod.clone();
        bad["spec"]["containers"][0]["resources"]["limits"]["cpu"] = json!("1");
        assert!(r.list(&list(vec![bad])).is_err());
        let mut r = make();
        let mut bad = pod.clone();
        bad["metadata"]["annotations"] = json!({"kubernetes.io/limit-ranger":"LimitRanger plugin set: cpu limit for container step"});
        assert!(r.list(&list(vec![bad])).is_err());
        let mut r = make();
        let mut bad = pod.clone();
        let ro = bad["spec"]["containers"][0]["volumeMounts"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|m| m["readOnly"] == true)
            .unwrap();
        ro["readOnly"] = json!(false);
        assert!(r.list(&list(vec![bad])).is_err());
        let mut r = make();
        r.list(&list(vec![pod.clone()])).unwrap();
        let mut replaced = pod.clone();
        replaced["metadata"]["uid"] = json!("replacement");
        assert!(r.list(&list(vec![replaced])).is_err());
        let mut r = make();
        let mut bad = pod.clone();
        bad["status"]["containerStatuses"][0]["imageID"] =
            json!(format!("sha256:{}", "b".repeat(64)));
        let p = r.list(&list(vec![bad])).unwrap().unwrap();
        assert!(
            r.finish(&p, &crate::kube::cluster::outcome_of(&p, 1, true))
                .is_err()
        );
    }

    #[tokio::test]
    async fn strict_cluster_refuses_changed_terminal_receipt_and_cleans_exact_job() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let (sent, created, pod) = fixture();
        let first = created.clone();
        let current = created.clone();
        let observed = Arc::new(AtomicUsize::new(0));
        let listed = observed.clone();
        let deleted = Arc::new(AtomicUsize::new(0));
        let cleanup = deleted.clone();
        let app = Router::new()
            .route(
                "/apis/batch/v1/namespaces/qed-verify/jobs",
                post(move || {
                    let c = first.clone();
                    async move { Json(c) }
                }),
            )
            .route(
                "/apis/batch/v1/namespaces/qed-verify/jobs/qed-x-001-step",
                get(move || {
                    let c = current.clone();
                    async move { Json(c) }
                })
                .delete(move |Json(body): Json<Value>| {
                    let cleanup = cleanup.clone();
                    async move {
                        assert_eq!(body["preconditions"]["uid"], "job-uid");
                        cleanup.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"apiVersion":"v1","kind":"Status","status":"Success"}))
                    }
                }),
            )
            .route(
                "/api/v1/namespaces/qed-verify/pods",
                get(move || {
                    let mut p = pod.clone();
                    let n = listed.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if n > 0 {
                            p["metadata"]["uid"] = json!("different-pod");
                        }
                        Json(list(vec![p]))
                    }
                }),
            )
            .route(
                "/api/v1/namespaces/qed-verify/pods/qed-x-001-step-pod/log",
                get(|| async { "ordinary log\n" }),
            );
        let k = KubeCluster::new(kube::Client::new(app, "qed-verify"), "qed-verify");
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        assert!(
            k.run_job(&sent, Duration::from_secs(4), &tx, false)
                .await
                .is_err()
        );
        assert_eq!(observed.load(Ordering::SeqCst), 2);
        assert_eq!(deleted.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn strict_cluster_reads_complete_exact_terminal_and_deletes_by_uid() {
        let (sent, created, pod) = fixture();
        let c1 = created.clone();
        let c2 = created.clone();
        let app = Router::new()
            .route(
                "/apis/batch/v1/namespaces/qed-verify/jobs",
                post(move || {
                    let c = c1.clone();
                    async move { Json(c) }
                }),
            )
            .route(
                "/apis/batch/v1/namespaces/qed-verify/jobs/qed-x-001-step",
                get(move || {
                    let c = c2.clone();
                    async move { Json(c) }
                })
                .delete(|Json(body): Json<Value>| async move {
                    assert_eq!(body["preconditions"]["uid"], "job-uid");
                    Json(json!({"apiVersion":"v1","kind":"Status","status":"Success"}))
                }),
            )
            .route(
                "/api/v1/namespaces/qed-verify/pods",
                get(move |uri: Uri| {
                    let p = pod.clone();
                    async move {
                        let q = uri.query().unwrap_or_default();
                        assert!(q.split('&').any(|x| x == "limit=64"));
                        assert!(!q.split('&').any(|x| x.starts_with("labelSelector=")));
                        Json(list(vec![p]))
                    }
                }),
            )
            .route(
                "/api/v1/namespaces/qed-verify/pods/qed-x-001-step-pod/log",
                get(|uri: Uri| async move {
                    assert!(
                        uri.query()
                            .unwrap_or_default()
                            .split('&')
                            .any(|x| x == "container=step")
                    );
                    "ordinary log\n"
                }),
            );
        let k = KubeCluster::new(kube::Client::new(app, "qed-verify"), "qed-verify");
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let ran = k
            .run_job(&sent, Duration::from_secs(4), &tx, false)
            .await
            .unwrap();
        assert_eq!(ran.outcome.exit_code, Some(0));
        assert_eq!(ran.node.as_deref(), Some("node-a"));
        assert!(
            ran.outcome
                .kubernetes_pod_timing
                .unwrap()
                .strict_dependency_readback
                .unwrap()
                .matches(
                    created["spec"]["template"]["spec"]["containers"][0]["image"]
                        .as_str()
                        .unwrap(),
                    Some(0),
                    None
                )
        );
    }
}
