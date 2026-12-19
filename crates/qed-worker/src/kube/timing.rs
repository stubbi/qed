//! Timing from the API server's status, for evidence only.

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use qed_verify::telemetry::KubernetesPodTiming;

/// One Job's last observed Pod status, plus the Job fields and monotonic worker intervals.
#[derive(Default)]
pub(super) struct Observed {
    job_created: Option<Time>,
    job_completed: Option<Time>,
    pod_created: Option<Time>,
    pod_scheduled: Option<Time>,
    pod_started: Option<Time>,
    container_started: Option<Time>,
    container_finished: Option<Time>,
    pub(super) api_wait_until_non_pending_ms: Option<u64>,
    pub(super) log_follow_elapsed_ms: Option<u64>,
    pub(super) terminal_status_poll_elapsed_ms: Option<u64>,
    /// How the step's container ended, as its pod's status said ([`super::cluster::ended_status`]).
    pub(super) ended: Option<k8s_openapi::api::core::v1::PodStatus>,
}

impl Observed {
    pub(super) fn job(&mut self, job: &Job) {
        if let Some(created) = &job.metadata.creation_timestamp {
            self.job_created = Some(created.clone());
        }
        self.job_completed = job.status.as_ref().and_then(|s| s.completion_time.clone());
    }

    pub(super) fn pod(&mut self, pod: &Pod) {
        self.pod_created = pod.metadata.creation_timestamp.clone();
        let status = pod.status.as_ref();
        self.pod_scheduled = status
            .and_then(|s| s.conditions.as_ref())
            .and_then(|c| {
                c.iter()
                    .find(|c| c.type_ == "PodScheduled" && c.status == "True")
            })
            .and_then(|c| c.last_transition_time.clone());
        self.pod_started = status.and_then(|s| s.start_time.clone());
        let term = status
            .and_then(|s| s.container_statuses.as_ref())
            .and_then(|c| c.first())
            .and_then(|c| c.state.as_ref())
            .and_then(|s| s.terminated.as_ref());
        self.container_started = term.and_then(|t| t.started_at.clone());
        self.container_finished = term.and_then(|t| t.finished_at.clone());
    }

    pub(super) fn finish(&self) -> KubernetesPodTiming {
        let between = |start: &Option<Time>, finish: &Option<Time>| {
            let start = start.as_ref()?.0;
            let finish = finish.as_ref()?.0;
            if start.as_second() <= 0 || finish < start {
                return None;
            }
            u64::try_from(finish.duration_since(start).as_millis()).ok()
        };
        KubernetesPodTiming {
            job_created_to_pod_created_ms: between(&self.job_created, &self.pod_created),
            pod_created_to_scheduled_ms: between(&self.pod_created, &self.pod_scheduled),
            pod_scheduled_to_start_ms: between(&self.pod_scheduled, &self.pod_started),
            pod_start_to_container_start_ms: between(&self.pod_started, &self.container_started),
            container_finish_to_job_completion_ms: between(
                &self.container_finished,
                &self.job_completed,
            ),
            api_wait_until_non_pending_ms: self.api_wait_until_non_pending_ms,
            log_follow_elapsed_ms: self.log_follow_elapsed_ms,
            terminal_status_poll_elapsed_ms: self.terminal_status_poll_elapsed_ms,
            strict_dependency_readback: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn job() -> Job {
        serde_json::from_value(json!({
            "metadata": {"name": "step", "creationTimestamp": "2026-01-02T03:04:00Z"},
            "status": {"completionTime": "2026-01-02T03:04:16Z"}
        }))
        .unwrap()
    }

    fn pod() -> Pod {
        serde_json::from_value(json!({
            "metadata": {"name": "step-pod", "creationTimestamp": "2026-01-02T03:04:01Z"},
            "status": {
                "phase": "Succeeded",
                "conditions": [{"type": "PodScheduled", "status": "True", "lastTransitionTime": "2026-01-02T03:04:03Z"}],
                "startTime": "2026-01-02T03:04:04Z",
                "containerStatuses": [{"name": "step", "ready": false, "restartCount": 0, "image": "i", "imageID": "", "state": {"terminated": {"exitCode": 0,
                    "startedAt": "2026-01-02T03:04:09Z", "finishedAt": "2026-01-02T03:04:15Z"}}}]
            }
        })).unwrap()
    }

    #[test]
    fn phase_durations_use_each_reported_endpoint() {
        let mut observed = Observed::default();
        observed.job(&job());
        observed.pod(&pod());
        let timing = observed.finish();
        assert_eq!(timing.job_created_to_pod_created_ms, Some(1000));
        assert_eq!(timing.pod_created_to_scheduled_ms, Some(2000));
        assert_eq!(timing.pod_scheduled_to_start_ms, Some(1000));
        assert_eq!(timing.pod_start_to_container_start_ms, Some(5000));
        assert_eq!(timing.container_finish_to_job_completion_ms, Some(1000));
        assert_eq!(timing.api_wait_until_non_pending_ms, None);
    }

    #[test]
    fn missing_sentinel_and_unordered_times_are_not_durations() {
        let mut observed = Observed::default();
        let mut j = job();
        j.metadata.creation_timestamp = None;
        let mut p = pod();
        let status = p.status.as_mut().unwrap();
        let condition = &mut status.conditions.as_mut().unwrap()[0];
        condition.status = "False".into();
        status.start_time = Some(serde_json::from_value(json!("0001-01-01T00:00:00Z")).unwrap());
        observed.job(&j);
        observed.pod(&p);
        let timing = observed.finish();
        assert_eq!(timing.job_created_to_pod_created_ms, None);
        assert_eq!(timing.pod_created_to_scheduled_ms, None);
        assert_eq!(timing.pod_scheduled_to_start_ms, None);
        assert_eq!(timing.pod_start_to_container_start_ms, None);
        assert_eq!(timing.container_finish_to_job_completion_ms, Some(1000));

        let mut p = pod();
        p.status.as_mut().unwrap().start_time =
            Some(serde_json::from_value(json!("2026-01-02T03:04:10Z")).unwrap());
        j.status.as_mut().unwrap().completion_time =
            Some(serde_json::from_value(json!("2026-01-02T03:04:14Z")).unwrap());
        observed.job(&j);
        observed.pod(&p);
        let timing = observed.finish();
        assert_eq!(timing.pod_start_to_container_start_ms, None);
        assert_eq!(timing.container_finish_to_job_completion_ms, None);
    }

    #[test]
    fn old_attempt_json_round_trips_and_zero_is_not_missing() {
        use qed_verify::telemetry::KubernetesAttemptTiming;
        let mut attempt = KubernetesAttemptTiming::default();
        let old = serde_json::to_value(&attempt).unwrap();
        assert!(old.get("pod_timing").is_none());
        assert_eq!(
            serde_json::from_value::<KubernetesAttemptTiming>(old).unwrap(),
            attempt
        );
        attempt.pod_timing = Some(KubernetesPodTiming {
            log_follow_elapsed_ms: Some(0),
            ..Default::default()
        });
        let evidence = serde_json::to_value(&attempt).unwrap();
        assert_eq!(evidence["pod_timing"]["log_follow_elapsed_ms"], json!(0));
        assert!(evidence["pod_timing"]["pod_created_to_scheduled_ms"].is_null());
        assert_eq!(
            serde_json::from_value::<KubernetesAttemptTiming>(evidence).unwrap(),
            attempt
        );
    }

    #[test]
    fn a_later_pod_snapshot_does_not_inherit_unobserved_times() {
        let mut observed = Observed::default();
        observed.job(&job());
        observed.pod(&pod());
        let mut p = pod();
        p.metadata.name = Some("replacement".into());
        p.status = None;
        observed.pod(&p);
        let timing = observed.finish();
        assert_eq!(timing.pod_created_to_scheduled_ms, None);
        assert_eq!(timing.pod_start_to_container_start_ms, None);
        assert_eq!(timing.container_finish_to_job_completion_ms, None);
    }
}
