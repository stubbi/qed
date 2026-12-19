//! Monotonic worker measurements around staging. These never influence a verdict.

use std::time::Instant;

use qed_verify::local::Outcome;
use qed_verify::telemetry::{
    AssignmentOverlapTiming, KubernetesCollectorTiming, KubernetesStageTiming, StagingPhase,
};

use super::elapsed_ms;

pub(super) struct StageMeasurement {
    started: Instant,
    evidence: KubernetesStageTiming,
}

impl StageMeasurement {
    pub(super) fn new(phase: StagingPhase) -> Self {
        Self {
            started: Instant::now(),
            evidence: KubernetesStageTiming {
                phase,
                elapsed_ms: 0,
                copy_wait_ms: None,
                placement_wait_ms: None,
                collector: None,
            },
        }
    }

    pub(super) fn copy_wait(&mut self, started: Instant) {
        self.evidence.copy_wait_ms = Some(
            self.evidence
                .copy_wait_ms
                .unwrap_or(0)
                .saturating_add(elapsed_ms(started)),
        );
    }

    pub(super) fn placement_wait(&mut self, started: Instant) {
        self.evidence.placement_wait_ms = Some(elapsed_ms(started));
    }

    pub(super) fn collected(
        &mut self,
        started: Instant,
        outcome: Option<&Outcome>,
        assignment_overlap: Option<AssignmentOverlapTiming>,
    ) {
        let mut collector = KubernetesCollectorTiming {
            start_offset_ms: started.saturating_duration_since(self.started).as_millis() as u64,
            job_elapsed_ms: elapsed_ms(started),
            assignment_overlap,
            ..Default::default()
        };
        if let Some(outcome) = outcome {
            collector.api_wait_elapsed_ms = Some(outcome.wall_ms);
            collector.container_wall_ms = outcome.container_wall_ms;
            collector.pod_timing = outcome.kubernetes_pod_timing.clone();
            collector.job_exit_code = outcome.exit_code;
            collector.job_signal = outcome.signal;
            collector.job_timed_out = Some(outcome.timed_out);
            collector.job_out_of_memory = Some(outcome.out_of_memory.is_some());
            collector.job_sandbox_fault = Some(outcome.sandbox_error.is_some());
        }
        self.evidence.collector = Some(collector);
    }

    pub(super) fn finish(mut self) -> KubernetesStageTiming {
        self.evidence.elapsed_ms = elapsed_ms(self.started);
        self.evidence
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qed_verify::telemetry::{AssignmentOverlapSample, KubernetesPodTiming};
    use std::time::Duration;

    #[test]
    fn collector_retains_actual_status_and_api_observations() {
        let mut stage = StageMeasurement::new(StagingPhase::In);
        let pod = KubernetesPodTiming {
            pod_start_to_container_start_ms: Some(12),
            api_wait_until_non_pending_ms: Some(15),
            ..Default::default()
        };
        let outcome = Outcome {
            exit_code: Some(2),
            wall_ms: 18,
            container_wall_ms: Some(3),
            kubernetes_pod_timing: Some(pod.clone()),
            ..Default::default()
        };
        stage.copy_wait(Instant::now() - Duration::from_millis(4));
        stage.copy_wait(Instant::now() - Duration::from_millis(6));
        stage.placement_wait(Instant::now());
        stage.collected(Instant::now(), Some(&outcome), None);
        let evidence = stage.finish();
        assert!(evidence.copy_wait_ms.unwrap() >= 10);
        assert!(evidence.placement_wait_ms.is_some());
        let collector = evidence.collector.unwrap();
        assert_eq!(collector.api_wait_elapsed_ms, Some(18));
        assert_eq!(collector.container_wall_ms, Some(3));
        assert_eq!(collector.pod_timing, Some(pod));
        assert_eq!(collector.job_exit_code, Some(2));
        assert_eq!(collector.job_signal, None);
        assert_eq!(collector.job_timed_out, Some(false));
        assert_eq!(collector.job_out_of_memory, Some(false));
        assert_eq!(collector.job_sandbox_fault, Some(false));
        assert!(collector.start_offset_ms + collector.job_elapsed_ms <= evidence.elapsed_ms);
    }

    #[test]
    fn a_typed_error_has_a_job_interval_without_invented_status() {
        let mut stage = StageMeasurement::new(StagingPhase::Out);
        let assignment = AssignmentOverlapTiming {
            early: None,
            terminal: Some(AssignmentOverlapSample {
                tracked_other_runs: 1,
                other_runs_with_unknown_assignment: 1,
                ..Default::default()
            }),
        };
        stage.collected(Instant::now(), None, Some(assignment));
        let evidence = stage.finish();
        assert_eq!(evidence.phase, StagingPhase::Out);
        let collector = evidence.collector.unwrap();
        assert_eq!(collector.api_wait_elapsed_ms, None);
        assert_eq!(collector.container_wall_ms, None);
        assert_eq!(collector.pod_timing, None);
        assert_eq!(collector.assignment_overlap, Some(assignment));
        assert_eq!(collector.job_exit_code, None);
        assert_eq!(collector.job_timed_out, None);
        assert_eq!(collector.job_out_of_memory, None);
        assert_eq!(collector.job_sandbox_fault, None);
    }

    #[test]
    fn a_noop_stage_has_no_collector_observation() {
        let mut stage = StageMeasurement::new(StagingPhase::Prestage);
        stage.copy_wait(Instant::now());
        let evidence = stage.finish();
        assert!(evidence.copy_wait_ms.is_some());
        assert_eq!(evidence.placement_wait_ms, None);
        assert_eq!(evidence.collector, None);
    }
}
