//! A rolling release can change the single allowed verifier between steps. Never take
//! an image from an event. At most, let another worker try the run with its own image.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{Event, Job};

// The policy can lag the new worker too, or the release can roll back.
const PAUSE: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct VerifierPin {
    image: String,
    until: Mutex<Option<Instant>>,
}

impl VerifierPin {
    pub(super) fn new(image: &str) -> Self {
        Self {
            image: image.to_owned(),
            ..Default::default()
        }
    }

    pub(super) fn ever_denied(&self) -> bool {
        self.until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub(super) fn paused(&self, now: Instant) -> bool {
        self.until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|until| now < until)
    }

    pub(super) fn pause_if_changed(
        &self,
        name: &str,
        uid: &str,
        job: &Job,
        event: &Event,
        now: Instant,
    ) -> bool {
        let object = &event.involved_object;
        if uid.is_empty()
            || job.metadata.name.as_deref() != Some(name)
            || job.metadata.uid.as_deref() != Some(uid)
            || job.metadata.namespace.is_none()
            || object.namespace != job.metadata.namespace
            || object.name != job.metadata.name
            || object.uid != job.metadata.uid
            || object.kind.as_deref() != Some("Job")
            || event.source.as_ref().and_then(|s| s.component.as_deref()) != Some("job-controller")
            || event.type_.as_deref() != Some("Warning")
            || event.reason.as_deref() != Some("FailedCreate")
        {
            return false;
        }
        let Some(pod) = job.spec.as_ref().and_then(|s| s.template.spec.as_ref()) else {
            return false;
        };
        let [container] = pod.containers.as_slice() else {
            return false;
        };
        if container.image.as_ref() != Some(&self.image)
            || pod.init_containers.as_ref().is_some_and(|c| !c.is_empty())
            || pod
                .ephemeral_containers
                .as_ref()
                .is_some_and(|c| !c.is_empty())
        {
            return false;
        }
        let (Some(here), Some(required)) = (
            digest(&self.image),
            event.message.as_deref().and_then(|m| denied_pin(name, m)),
        ) else {
            return false;
        };
        if here == required {
            return false;
        }
        *self.until.lock().unwrap_or_else(|e| e.into_inner()) = Some(now + PAUSE);
        true
    }
}

// Match the complete Job controller error, including the policy and binding. A different
// admission failure, even one quoting a pin, must keep its ordinary classification.
fn denied_pin<'a>(name: &str, message: &'a str) -> Option<&'a str> {
    let (suffix, pin) = message
        .strip_prefix("Error creating: pods \"")?
        .strip_prefix(name)?
        .strip_prefix('-')?
        .split_once(
            "\" is forbidden: ValidatingAdmissionPolicy 'qed-verify-sandboxed' \
            with binding 'qed-verify-sandboxed' denied request: \
            Pods in qed-verify must run the pinned verifier image ",
        )?;
    if !suffix.is_empty()
        && (suffix.len() != 5
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
    {
        return None;
    }
    digest(pin.strip_suffix('.')?)
}

// The release format validated by Cloud's verifier image policy tests.
fn digest(image: &str) -> Option<&str> {
    qed_verify::telemetry::StrictDependencyReadback::pinned_digest(image)
        .filter(|_| image.contains(":main-"))
}

#[cfg(test)]
mod tests {
    use axum::{Json, Router, routing::get};
    use serde_json::json;

    use super::super::{Cluster, KubeCluster};
    use super::*;

    const HERE: &str = "ghcr.io/stubbi/qed-verify:main-20261220005224-f99f9bf@sha256:\
        aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const DENIAL: &str = "Error creating: pods \"step-abcde\" is forbidden: ValidatingAdmissionPolicy \
        'qed-verify-sandboxed' with binding 'qed-verify-sandboxed' denied request: \
        Pods in qed-verify must run the pinned verifier image \
        ghcr.io/stubbi/qed-verify:main-20261220010101-bbb1234@sha256:\
        bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.";

    fn fixture() -> (Job, Event) {
        let job = serde_json::from_value(json!({
            "metadata": {"namespace": "qed-verify", "name": "step", "uid": "original"},
            "spec": {"template": {"spec": {"containers": [{"name": "verify", "image": HERE}]}}}
        }))
        .unwrap();
        let event = serde_json::from_value(json!({
            "involvedObject": {"kind":"Job", "namespace":"qed-verify", "name":"step", "uid":"original"},
            "source": {"component": "job-controller"}, "type": "Warning",
            "reason": "FailedCreate", "message": DENIAL
        })).unwrap();
        (job, event)
    }

    #[test]
    fn only_a_different_release_digest_from_the_named_policy_pauses_claims() {
        let (job, mut event) = fixture();
        let now = Instant::now();
        let pin = VerifierPin::new(HERE);
        for message in [
            DENIAL.replace("step-abcde", "other-abcde"),
            DENIAL.replacen("qed-verify-sandboxed", "other", 1),
            DENIAL.replace("binding 'qed-verify-sandboxed'", "binding 'other'"),
            DENIAL.replace("ghcr.io/stubbi", "other.example/stubbi"),
            DENIAL.replace(":main-20261220010101-bbb1234", ""),
            DENIAL.replace("20261220010101", "20261220"),
            DENIAL.replace("bbbbbbbb", "aaaaaaaa"),
            DENIAL.replace("sha256:", "sha256:f"),
            DENIAL.replace("sha256:", "sha256:Z"),
            format!("{DENIAL} another admission error"),
        ] {
            event.message = Some(message);
            assert!(!pin.pause_if_changed("step", "original", &job, &event, now));
        }
        event.message = Some(DENIAL.into());
        assert!(!pin.pause_if_changed("step", "replacement", &job, &event, now));
        let other = VerifierPin::new(&HERE.replace("aaaaaaaa", "cccccccc"));
        assert!(!other.pause_if_changed("step", "original", &job, &event, now));
        event.source = None;
        assert!(!pin.pause_if_changed("step", "original", &job, &event, now));
        assert!(!pin.paused(now));
        let (_, event) = fixture();
        assert!(pin.pause_if_changed("step", "original", &job, &event, now));
        assert!(pin.paused(now));
        assert!(!pin.paused(now + PAUSE));
        assert!(
            pin.ever_denied(),
            "a claim retry does not establish admission"
        );
    }

    #[tokio::test]
    async fn only_this_jobs_pin_denial_returns_the_run_to_the_queue() {
        let (job, event) = fixture();
        let failure = |uid: &str, message: &str, at: &str| {
            let mut item = json!(event);
            item["involvedObject"]["uid"] = json!(uid);
            item["lastTimestamp"] = json!(at);
            item["message"] = json!(message);
            item
        };
        let other = "Error creating: pods \"step-abcde\" is forbidden: runtime class refused";
        let stale = failure("stale", DENIAL, "2026-12-20T10:00:03Z");
        for (events, expected, retry) in [
            (vec![stale.clone()], DENIAL, false),
            (
                vec![
                    failure("original", DENIAL, "2026-12-20T10:00:02Z"),
                    failure("original", other, "2026-12-20T10:00:01Z"),
                    stale.clone(),
                ],
                DENIAL,
                true,
            ),
            (
                vec![
                    failure("original", other, "2026-12-20T10:00:02Z"),
                    failure("original", DENIAL, "2026-12-20T10:00:01Z"),
                    stale,
                ],
                other,
                false,
            ),
        ] {
            let live = job.clone();
            let api = Router::new()
                .route(
                    "/apis/batch/v1/namespaces/qed-verify/jobs/step",
                    get(move || async move { Json(live) }),
                )
                .route(
                    "/api/v1/namespaces/qed-verify/pods",
                    get(|| async {
                        Json(json!({"kind":"PodList", "apiVersion":"v1", "items":[]}))
                    }),
                )
                .route(
                    "/api/v1/namespaces/qed-verify/events",
                    get(move || async move {
                        Json(json!({"kind":"EventList", "apiVersion":"v1", "items":events}))
                    }),
                );
            let mut cluster = KubeCluster::new(kube::Client::new(api, "qed-verify"), "qed-verify")
                .with_verifier(HERE);
            cluster.patience.create = Duration::ZERO;
            let (log, _) = tokio::sync::mpsc::channel(1);
            let result = cluster
                .wait(
                    "step",
                    Duration::from_secs(5),
                    &log,
                    Some((&job, &job)),
                    false,
                )
                .await;
            assert_eq!(cluster.verifier_paused(), retry);
            if retry {
                let err = result.unwrap_err();
                let refusal = crate::room::no_room(&err).unwrap();
                assert!(refusal.why.contains("image pin change"));
                assert!(!refusal.no_node);
            } else {
                assert_eq!(
                    result.unwrap().sandbox_error,
                    Some(format!("the cluster refused the step's pod: {expected}"))
                );
            }
        }
    }
}
