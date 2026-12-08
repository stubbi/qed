//! Held exact Job and Pod identity readback. This is compiled only in tests.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use k8s_openapi::api::batch::v1::{Job, JobSpec};
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{Api, ListParams, ObjectList};

/// Bound the entire single observation. Do not follow continuation or accept a prefix.
const MAX_PODS: u32 = 64;
const MAX_READBACK: Duration = Duration::from_secs(2);

#[derive(Debug, Eq, PartialEq)]
enum Problem {
    JobIdentity,
    IncompleteList,
    MultiplePods,
    PodIdentity,
}

#[derive(Debug, Eq, PartialEq)]
enum Phase {
    JobBefore,
    Pods,
    JobAfter,
}

#[derive(Debug)]
enum Failure {
    Ambiguous(Problem),
    Api { phase: Phase, source: kube::Error },
    Timeout,
}

#[derive(Debug, Eq, PartialEq)]
struct PodIdentity {
    name: String,
    uid: String,
}

/// A snapshot of identity and assignment, not proof of an exclusive placement, object drain,
/// terminal status, log completeness or an artifact's origin.
#[derive(Debug, Eq, PartialEq)]
enum Observation {
    Absent,
    Unassigned(PodIdentity),
    Assigned { pod: PodIdentity, node: String },
}

/// A snapshot of the exact API-created Job. The caller supplies the trusted namespace/name
/// and QED labels from its submitted spec, not from a label list or a submitted proof.
/// Before using this for transport or grants the caller must also qualify any API-defaulted
/// spec against the immutable intended spec. This helper compares the entire returned spec
/// on both subsequent reads; it does not claim that admission preserved every intended field.
struct ExpectedJob {
    namespace: String,
    name: String,
    uid: String,
    labels: BTreeMap<String, String>,
    spec: JobSpec,
}

fn exact_qed_labels(meta: &ObjectMeta, expected: &BTreeMap<String, String>) -> bool {
    meta.labels.as_ref().is_some_and(|actual| {
        actual
            .iter()
            .filter(|(k, _)| k.starts_with("qed.so/"))
            .eq(expected.iter())
    })
}

fn managed_labels_match(meta: &ObjectMeta, name: &str, uid: &str) -> bool {
    meta.labels.as_ref().is_none_or(|labels| {
        ["batch.kubernetes.io/job-name", "job-name"]
            .iter()
            .all(|key| labels.get(*key).is_none_or(|v| v == name))
            && ["batch.kubernetes.io/controller-uid", "controller-uid"]
                .iter()
                .all(|key| labels.get(*key).is_none_or(|v| v == uid))
    })
}

fn matching_job_template(
    spec: &JobSpec,
    expected: &BTreeMap<String, String>,
    name: &str,
    uid: &str,
) -> bool {
    spec.template
        .metadata
        .as_ref()
        .is_some_and(|m| exact_qed_labels(m, expected) && managed_labels_match(m, name, uid))
        && spec.template.spec.is_some()
}

impl ExpectedJob {
    fn from_created(
        namespace: &str,
        name: &str,
        labels: &BTreeMap<String, String>,
        created: &Job,
    ) -> Result<Self, Failure> {
        let ambiguous = || Failure::Ambiguous(Problem::JobIdentity);
        if namespace.is_empty()
            || name.is_empty()
            || labels.get("qed.so/run").is_none_or(String::is_empty)
            || labels.get("qed.so/step").is_none_or(String::is_empty)
            || labels
                .iter()
                .any(|(k, v)| !k.starts_with("qed.so/") || v.is_empty())
        {
            return Err(ambiguous());
        }
        let uid = created
            .metadata
            .uid
            .as_ref()
            .filter(|uid| !uid.is_empty())
            .ok_or_else(ambiguous)?;
        let spec = created.spec.as_ref().ok_or_else(ambiguous)?;
        let e = Self {
            namespace: namespace.into(),
            name: name.into(),
            uid: uid.clone(),
            labels: labels.clone(),
            spec: spec.clone(),
        };
        e.check_job(created)?;
        Ok(e)
    }

    fn check_job(&self, job: &Job) -> Result<(), Failure> {
        let meta = &job.metadata;
        if meta.namespace.as_deref() != Some(&self.namespace)
            || meta.name.as_deref() != Some(&self.name)
            || meta.uid.as_deref() != Some(&self.uid)
            || meta.deletion_timestamp.is_some()
            || !exact_qed_labels(meta, &self.labels)
            || !managed_labels_match(meta, &self.name, &self.uid)
            || job.spec.as_ref() != Some(&self.spec)
            || !matching_job_template(&self.spec, &self.labels, &self.name, &self.uid)
        {
            return Err(Failure::Ambiguous(Problem::JobIdentity));
        }
        Ok(())
    }

    /// Find relevant objects from a complete namespace list, not a job-name label prefix.
    /// The labels may help identify an inconsistent relevant Pod but never identify its owner.
    fn relevant(&self, pod: &Pod) -> bool {
        let meta = &pod.metadata;
        meta.owner_references.as_ref().is_some_and(|owners| {
            owners
                .iter()
                .any(|o| o.uid == self.uid || (o.kind == "Job" && o.name == self.name))
        }) || meta.labels.as_ref().is_some_and(|labels| {
            ["batch.kubernetes.io/job-name", "job-name"]
                .iter()
                .any(|key| labels.get(*key) == Some(&self.name))
                || ["batch.kubernetes.io/controller-uid", "controller-uid"]
                    .iter()
                    .any(|key| labels.get(*key) == Some(&self.uid))
        })
    }

    fn check_pod(&self, pod: &Pod) -> Result<Observation, Failure> {
        let ambiguous = || Failure::Ambiguous(Problem::PodIdentity);
        let meta = &pod.metadata;
        if meta.namespace.as_deref() != Some(&self.namespace)
            || meta.deletion_timestamp.is_some()
            || !exact_qed_labels(meta, &self.labels)
            || !managed_labels_match(meta, &self.name, &self.uid)
        {
            return Err(ambiguous());
        }
        let name = meta
            .name
            .as_ref()
            .filter(|s| !s.is_empty())
            .ok_or_else(ambiguous)?;
        let uid = meta
            .uid
            .as_ref()
            .filter(|s| !s.is_empty() && *s != &self.uid)
            .ok_or_else(ambiguous)?;
        let mut controllers = meta
            .owner_references
            .iter()
            .flatten()
            .filter(|o| o.controller == Some(true));
        let owner = controllers.next().ok_or_else(ambiguous)?;
        if controllers.next().is_some()
            || owner.api_version != "batch/v1"
            || owner.kind != "Job"
            || owner.name != self.name
            || owner.uid != self.uid
            || meta
                .owner_references
                .iter()
                .flatten()
                .filter(|o| o.uid == self.uid || (o.kind == "Job" && o.name == self.name))
                .count()
                != 1
        {
            return Err(ambiguous());
        }
        let labels = meta.labels.as_ref().ok_or_else(ambiguous)?;
        if self
            .spec
            .template
            .metadata
            .as_ref()
            .and_then(|m| m.labels.as_ref())
            .is_some_and(|expected| expected.iter().any(|(k, v)| labels.get(k) != Some(v)))
        {
            return Err(ambiguous());
        }
        let spec = pod.spec.as_ref().ok_or_else(ambiguous)?;
        let pod = PodIdentity {
            name: name.clone(),
            uid: uid.clone(),
        };
        match spec.node_name.as_ref().filter(|s| !s.is_empty()) {
            Some(node) => Ok(Observation::Assigned {
                pod,
                node: node.clone(),
            }),
            None => Ok(Observation::Unassigned(pod)),
        }
    }

    fn classify(&self, list: ObjectList<Pod>) -> Result<Observation, Failure> {
        if list.types.api_version != "v1"
            || list.types.kind != "PodList"
            || list
                .metadata
                .resource_version
                .as_ref()
                .is_none_or(String::is_empty)
            || list
                .metadata
                .continue_
                .as_ref()
                .is_some_and(|s| !s.is_empty())
            || list.metadata.remaining_item_count.is_some_and(|n| n != 0)
            || list.items.len() > MAX_PODS as usize
        {
            return Err(Failure::Ambiguous(Problem::IncompleteList));
        }
        // A complete namespace list should contain distinct nonempty object identities.
        let mut names = BTreeSet::new();
        let mut uids = BTreeSet::new();
        for p in &list.items {
            let m = &p.metadata;
            if m.namespace.as_deref() != Some(&self.namespace)
                || m.name
                    .as_ref()
                    .is_none_or(|n| n.is_empty() || !names.insert(n))
                || m.uid
                    .as_ref()
                    .is_none_or(|u| u.is_empty() || *u == self.uid || !uids.insert(u))
            {
                return Err(Failure::Ambiguous(Problem::PodIdentity));
            }
        }
        let mut relevant = list.items.iter().filter(|p| self.relevant(p));
        let Some(pod) = relevant.next() else {
            return Ok(Observation::Absent);
        };
        if relevant.next().is_some() {
            return Err(Failure::Ambiguous(Problem::MultiplePods));
        }
        self.check_pod(pod)
    }
}

async fn readback(
    client: &kube::Client,
    expected: &ExpectedJob,
    budget: Duration,
) -> Result<Observation, Failure> {
    if budget.is_zero() {
        return Err(Failure::Timeout);
    }
    let jobs: Api<Job> = Api::namespaced(client.clone(), &expected.namespace);
    let pods: Api<Pod> = Api::namespaced(client.clone(), &expected.namespace);
    tokio::time::timeout(budget.min(MAX_READBACK), async {
        let first = jobs
            .get_opt(&expected.name)
            .await
            .map_err(|source| Failure::Api {
                phase: Phase::JobBefore,
                source,
            })?;
        let Some(first) = first else {
            return Ok(Observation::Absent);
        };
        expected.check_job(&first)?;
        // Use the most recent consistent namespace list, no selector, no continuation.
        let list = pods
            .list(&ListParams::default().limit(MAX_PODS))
            .await
            .map_err(|source| Failure::Api {
                phase: Phase::Pods,
                source,
            })?;
        let observation = expected.classify(list)?;
        let last = jobs
            .get_opt(&expected.name)
            .await
            .map_err(|source| Failure::Api {
                phase: Phase::JobAfter,
                source,
            })?;
        let Some(last) = last else {
            return Ok(Observation::Absent);
        };
        expected.check_job(&last)?;
        Ok(observation)
    })
    .await
    .map_err(|_| Failure::Timeout)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{StatusCode, Uri};
    use axum::response::IntoResponse;
    use axum::{Json, Router, routing::get};
    use serde_json::{Value, json};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn labels() -> BTreeMap<String, String> {
        [
            ("qed.so/run".into(), "run-a".into()),
            ("qed.so/step".into(), "collect".into()),
            ("qed.so/placement-spread".into(), "trial".into()),
        ]
        .into()
    }

    fn job_value() -> Value {
        json!({
            "apiVersion":"batch/v1","kind":"Job",
            "metadata":{"name":"first","namespace":"test","uid":"job-uid","labels":labels()},
            "spec":{"backoffLimit":0,"template":{"metadata":{"labels":labels()},
                "spec":{"restartPolicy":"Never","containers":[{"name":"collect","image":"test-pinned"}]}}}
        })
    }

    fn pod_value() -> Value {
        json!({
            "apiVersion":"v1","kind":"Pod",
            "metadata":{"name":"first-pod","uid":"pod-uid","namespace":"test","labels":labels(),
                "ownerReferences":[{"apiVersion":"batch/v1","kind":"Job","name":"first",
                    "uid":"job-uid","controller":true}]},
            "spec":{"containers":[{"name":"collect","image":"test-pinned"}],"nodeName":"node-a"}
        })
    }

    fn expected() -> ExpectedJob {
        let created: Job = serde_json::from_value(job_value()).unwrap();
        ExpectedJob::from_created("test", "first", &labels(), &created).unwrap()
    }

    fn list(items: Vec<Value>) -> Value {
        json!({"apiVersion":"v1","kind":"PodList","metadata":{"resourceVersion":"123"},"items":items})
    }

    #[test]
    fn exact_job_receipt_requires_trusted_labels_and_identity() {
        let mut value = job_value();
        value["metadata"]["namespace"] = json!("other");
        assert!(
            ExpectedJob::from_created(
                "test",
                "first",
                &labels(),
                &serde_json::from_value(value).unwrap()
            )
            .is_err()
        );
        let mut value = job_value();
        value["metadata"]["uid"] = json!("");
        assert!(
            ExpectedJob::from_created(
                "test",
                "first",
                &labels(),
                &serde_json::from_value(value).unwrap()
            )
            .is_err()
        );
        let mut value = job_value();
        value["spec"]["template"]["metadata"]["labels"]["qed.so/run"] = json!("other");
        assert!(
            ExpectedJob::from_created(
                "test",
                "first",
                &labels(),
                &serde_json::from_value(value).unwrap()
            )
            .is_err()
        );
        let mut value = job_value();
        value["metadata"]["labels"]["qed.so/grant"] = json!("unexpected");
        assert!(
            ExpectedJob::from_created(
                "test",
                "first",
                &labels(),
                &serde_json::from_value(value).unwrap()
            )
            .is_err()
        );
    }

    #[test]
    fn full_list_distinguishes_absent_unassigned_and_exact_assigned() {
        let e = expected();
        let mut unrelated = pod_value();
        unrelated["metadata"]["name"] = json!("second-pod");
        unrelated["metadata"]["uid"] = json!("second-pod-uid");
        unrelated["metadata"]["ownerReferences"][0]["name"] = json!("second");
        unrelated["metadata"]["ownerReferences"][0]["uid"] = json!("second-job-uid");
        assert_eq!(
            e.classify(serde_json::from_value(list(vec![unrelated.clone()])).unwrap())
                .unwrap(),
            Observation::Absent
        );
        let mut pending = pod_value();
        pending["spec"]["nodeName"] = Value::Null;
        assert_eq!(
            e.classify(serde_json::from_value(list(vec![pending, unrelated.clone()])).unwrap())
                .unwrap(),
            Observation::Unassigned(PodIdentity {
                name: "first-pod".into(),
                uid: "pod-uid".into()
            })
        );
        assert_eq!(
            e.classify(serde_json::from_value(list(vec![unrelated, pod_value()])).unwrap())
                .unwrap(),
            Observation::Assigned {
                pod: PodIdentity {
                    name: "first-pod".into(),
                    uid: "pod-uid".into()
                },
                node: "node-a".into()
            }
        );
    }

    #[test]
    fn continued_or_missing_list_identity_cannot_prove_absence_or_assignment() {
        let e = expected();
        for metadata in [
            json!({"resourceVersion":"123","continue":"next"}),
            json!({"resourceVersion":"123","remainingItemCount":1}),
            json!({}),
        ] {
            let mut l = list(vec![pod_value()]);
            l["metadata"] = metadata;
            assert!(matches!(
                e.classify(serde_json::from_value(l).unwrap()),
                Err(Failure::Ambiguous(Problem::IncompleteList))
            ));
        }
    }

    #[test]
    fn relevant_pod_identity_must_be_unique_and_exact() {
        let e = expected();
        let mut other = pod_value();
        other["metadata"]["name"] = json!("first-pod-replacement");
        other["metadata"]["uid"] = json!("replacement-uid");
        assert!(matches!(
            e.classify(serde_json::from_value(list(vec![pod_value(), other])).unwrap()),
            Err(Failure::Ambiguous(Problem::MultiplePods))
        ));

        let mut no_controller = pod_value();
        no_controller["metadata"]["ownerReferences"][0]["controller"] = json!(false);
        let mut wrong_uid = pod_value();
        wrong_uid["metadata"]["ownerReferences"][0]["uid"] = json!("different-job-uid");
        let mut missing_uid = pod_value();
        missing_uid["metadata"]["uid"] = json!("");
        let mut wrong_label = pod_value();
        wrong_label["metadata"]["labels"]["qed.so/step"] = json!("build");
        let mut wrong_namespace = pod_value();
        wrong_namespace["metadata"]["namespace"] = json!("other");
        let mut duplicate_controller = pod_value();
        let owner = duplicate_controller["metadata"]["ownerReferences"][0].clone();
        duplicate_controller["metadata"]["ownerReferences"]
            .as_array_mut()
            .unwrap()
            .push(owner);
        for p in [
            no_controller,
            wrong_uid,
            missing_uid,
            wrong_label,
            wrong_namespace,
            duplicate_controller,
        ] {
            assert!(matches!(
                e.classify(serde_json::from_value(list(vec![p])).unwrap()),
                Err(Failure::Ambiguous(Problem::PodIdentity))
            ));
        }
    }

    #[tokio::test]
    async fn readback_requires_current_job_identity_on_both_sides_of_complete_list() {
        let seen = Arc::new(AtomicUsize::new(0));
        let reads = seen.clone();
        let api = Router::new()
            .route(
                "/apis/batch/v1/namespaces/test/jobs/first",
                get(move || {
                    let second = reads.fetch_add(1, Ordering::SeqCst) > 0;
                    async move {
                        let mut j = job_value();
                        if second {
                            j["spec"]["backoffLimit"] = json!(1);
                        }
                        Json(j)
                    }
                }),
            )
            .route(
                "/api/v1/namespaces/test/pods",
                get(|uri: Uri| async move {
                    assert!(
                        uri.query()
                            .unwrap_or_default()
                            .split('&')
                            .any(|q| q == "limit=64")
                    );
                    assert!(!uri.query().unwrap_or_default().contains("labelSelector"));
                    assert!(
                        !uri.query()
                            .unwrap_or_default()
                            .contains("resourceVersion=0")
                    );
                    Json(list(vec![pod_value()]))
                }),
            );
        let client = kube::Client::new(api, "test");
        assert!(matches!(
            readback(&client, &expected(), Duration::from_secs(2)).await,
            Err(Failure::Ambiguous(Problem::JobIdentity))
        ));
        assert_eq!(seen.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn api_readback_returns_exact_assignment_and_typed_failures() {
        let api = Router::new()
            .route(
                "/apis/batch/v1/namespaces/test/jobs/first",
                get(|| async { Json(job_value()) }),
            )
            .route(
                "/api/v1/namespaces/test/pods",
                get(|| async { Json(list(vec![pod_value()])) }),
            );
        let client = kube::Client::new(api, "test");
        assert!(
            matches!(readback(&client,&expected(),Duration::from_secs(2)).await,Ok(Observation::Assigned{node,..}) if node=="node-a")
        );

        let api = Router::new()
            .route("/apis/batch/v1/namespaces/test/jobs/first", get(|| async { (StatusCode::NOT_FOUND,Json(json!({"apiVersion":"v1","kind":"Status","status":"Failure","reason":"NotFound","message":"job absent","code":404}))).into_response() }));
        let client = kube::Client::new(api, "test");
        assert_eq!(
            readback(&client, &expected(), Duration::from_secs(2))
                .await
                .unwrap(),
            Observation::Absent
        );

        let api = Router::new()
            .route(
                "/apis/batch/v1/namespaces/test/jobs/first",
                get(|| async { Json(job_value()) }),
            )
            .route(
                "/api/v1/namespaces/test/pods",
                get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
            );
        let client = kube::Client::new(api, "test");
        let err = readback(&client, &expected(), Duration::from_secs(2))
            .await
            .unwrap_err();
        match err {
            Failure::Api {
                phase: Phase::Pods,
                source,
            } => assert!(!source.to_string().is_empty()),
            other => panic!("unexpected failure: {other:?}"),
        }

        let api = Router::new().route(
            "/apis/batch/v1/namespaces/test/jobs/first",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Json(job_value())
            }),
        );
        let client = kube::Client::new(api, "test");
        assert!(matches!(
            readback(&client, &expected(), Duration::from_millis(10)).await,
            Err(Failure::Timeout)
        ));
    }
    #[test]
    fn duplicate_list_identity_and_inconsistent_owner_metadata_are_unavailable() {
        let e = expected();
        let mut duplicate_uid = pod_value();
        duplicate_uid["metadata"]["name"] = json!("second-pod");
        duplicate_uid["metadata"]["ownerReferences"][0]["name"] = json!("second");
        duplicate_uid["metadata"]["ownerReferences"][0]["uid"] = json!("second-job-uid");
        let mut duplicate_owner = pod_value();
        let mut owner = duplicate_owner["metadata"]["ownerReferences"][0].clone();
        owner["controller"] = json!(false);
        duplicate_owner["metadata"]["ownerReferences"]
            .as_array_mut()
            .unwrap()
            .push(owner);
        for items in [vec![pod_value(), duplicate_uid], vec![duplicate_owner]] {
            assert!(matches!(
                e.classify(serde_json::from_value(list(items)).unwrap()),
                Err(Failure::Ambiguous(Problem::PodIdentity))
            ));
        }
        let mut managed = job_value();
        managed["spec"]["template"]["metadata"]["labels"]["batch.kubernetes.io/controller-uid"] =
            json!("inconsistent");
        assert!(
            ExpectedJob::from_created(
                "test",
                "first",
                &labels(),
                &serde_json::from_value(managed).unwrap()
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn no_read_is_made_when_absolute_budget_has_expired() {
        let count = Arc::new(AtomicUsize::new(0));
        let reads = count.clone();
        let api = Router::new().route(
            "/apis/batch/v1/namespaces/test/jobs/first",
            get(move || {
                reads.fetch_add(1, Ordering::SeqCst);
                async move { Json(job_value()) }
            }),
        );
        let client = kube::Client::new(api, "test");
        assert!(matches!(
            readback(&client, &expected(), Duration::ZERO).await,
            Err(Failure::Timeout)
        ));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn a_vanished_or_recreated_job_cannot_supply_a_late_assignment() {
        for disappeared in [false, true] {
            let reads = Arc::new(AtomicUsize::new(0));
            let api = Router::new().route(
                "/apis/batch/v1/namespaces/test/jobs/first",
                get(move || {
                    let second = reads.fetch_add(1, Ordering::SeqCst) > 0;
                    async move {
                        if second && disappeared {
                            return (StatusCode::NOT_FOUND, Json(json!({"apiVersion":"v1","kind":"Status","status":"Failure","reason":"NotFound","message":"job absent","code":404}))).into_response();
                        }
                        let mut job = job_value();
                        if second { job["metadata"]["uid"] = json!("replacement-uid"); }
                        Json(job).into_response()
                    }
                }),
            ).route("/api/v1/namespaces/test/pods",get(|| async { Json(list(vec![pod_value()])) }));
            let client = kube::Client::new(api, "test");
            let result = readback(&client, &expected(), Duration::from_secs(2)).await;
            if disappeared {
                assert_eq!(result.unwrap(), Observation::Absent);
            } else {
                assert!(matches!(
                    result,
                    Err(Failure::Ambiguous(Problem::JobIdentity))
                ));
            }
        }
    }

    #[test]
    fn exact_grant_label_is_preserved_without_a_trial_label() {
        let mut grant_labels = labels();
        grant_labels.remove("qed.so/placement-spread");
        grant_labels.insert("qed.so/placement-grant".into(), "grant-a".into());
        let mut j = job_value();
        j["metadata"]["labels"] = json!(grant_labels);
        j["spec"]["template"]["metadata"]["labels"] = json!(grant_labels);
        let e = ExpectedJob::from_created(
            "test",
            "first",
            &grant_labels,
            &serde_json::from_value(j).unwrap(),
        )
        .unwrap();
        let mut p = pod_value();
        p["metadata"]["labels"] = json!(grant_labels);
        assert!(matches!(
            e.classify(serde_json::from_value(list(vec![p])).unwrap()),
            Ok(Observation::Assigned { .. })
        ));
        assert!(matches!(
            e.classify(serde_json::from_value(list(vec![pod_value()])).unwrap()),
            Err(Failure::Ambiguous(Problem::PodIdentity))
        ));
    }
}
