//! One bounded Pod watch. Its result is only permission to poll the usual API status sooner.

use std::time::Duration;

use futures::StreamExt;
use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, WatchEvent, WatchParams};

use super::wake_policy::{self, Owner};

const WATCH_SECONDS: u32 = 60;
const MAX_EVENTS: usize = 128;

fn eligible(pod: &Pod, job: &str, uid: &str) -> bool {
    let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
    let owners = pod
        .metadata
        .owner_references
        .iter()
        .flatten()
        .map(|o| Owner {
            api_version: &o.api_version,
            kind: &o.kind,
            name: &o.name,
            uid: &o.uid,
            controller: o.controller == Some(true),
        });
    pod.metadata
        .name
        .as_ref()
        .is_some_and(|name| !name.is_empty())
        && wake_policy::wakes(phase, job, uid, owners)
}

/// Use the ordinary list's resourceVersion to avoid a gap between list and watch. One watch
/// request and at most one notification per Job. Dropping this future closes the watch.
/// If the watch cannot establish a hint, remain pending so the ordinary sleep still runs.
pub(super) async fn watch(pods: Api<Pod>, job: String, uid: String, version: String) {
    let result = tokio::time::timeout(Duration::from_secs(u64::from(WATCH_SECONDS)), async {
        let params = WatchParams::default()
            .labels(&format!("batch.kubernetes.io/job-name={job}"))
            .timeout(WATCH_SECONDS);
        let Ok(events) = pods.watch(&params, &version).await else {
            return false;
        };
        futures::pin_mut!(events);
        for _ in 0..MAX_EVENTS {
            match events.next().await {
                Some(Ok(WatchEvent::Added(pod) | WatchEvent::Modified(pod))) => {
                    if eligible(&pod, &job, &uid) {
                        return true;
                    }
                }
                Some(Ok(WatchEvent::Bookmark(_) | WatchEvent::Deleted(_))) => {}
                Some(Ok(WatchEvent::Error(_)) | Err(_)) | None => return false,
            }
        }
        false
    })
    .await;
    if !matches!(result, Ok(true)) {
        // An unavailable hint is not a status change and does not wake an extra direct poll.
        std::future::pending::<()>().await;
    }
}
