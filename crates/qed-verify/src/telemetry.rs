//! Optional measurements supplied by trusted executors. They are evidence for operations and
//! performance analysis, never inputs to a verdict.

use serde::{Deserialize, Serialize};

/// Packed payload sizes of completed staging operations, excluding plans, indexes and
/// retransmissions. This is not a count of network traffic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct StageArchiveSize {
    pub codec: crate::wire::Codec,
    pub raw_bytes: u64,
    pub wire_bytes: u64,
}

pub use qed_core::package::StrictDependencyReadback;

/// Additional intervals from the already-read Job and Pod status and the worker's API wait.
/// Status intervals may span different clocks. Report only ordered, non-sentinel endpoints;
/// these are observations, not a measurement of image pull or volume setup in isolation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct KubernetesPodTiming {
    pub job_created_to_pod_created_ms: Option<u64>,
    pub pod_created_to_scheduled_ms: Option<u64>,
    pub pod_scheduled_to_start_ms: Option<u64>,
    pub pod_start_to_container_start_ms: Option<u64>,
    pub container_finish_to_job_completion_ms: Option<u64>,
    /// From the start of API wait to the first observed non-Pending Pod.
    pub api_wait_until_non_pending_ms: Option<u64>,
    /// Includes opening the log stream, the running container's output and transport waits.
    pub log_follow_elapsed_ms: Option<u64>,
    /// From the end of log follow to observing terminal Pod status or reaching the deadline.
    pub terminal_status_poll_elapsed_ms: Option<u64>,
    /// Present only for a selected exact dependency Job's validated terminal readback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict_dependency_readback: Option<StrictDependencyReadback>,
}

/// Why a reduced-memory counted replay must be retried at the full limit. Only the API's
/// memory-limit status is labelled out of memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanaryFailure {
    OutOfMemory,
    Timeout,
    Fault,
    ExitCode,
    Signal,
    MissingExitCode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanaryDisposition {
    NoOutcome,
    Accepted,
    RetryFull,
    InsufficientBudget,
}

/// Evidence on the reduced-limit attempt. The subsequent full-limit attempt (if tried) has
/// its own ordinary ordered status and timing. NoOutcome preserves typed executor errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct ReplayMemoryCanaryTiming {
    pub full_limit_bytes: u64,
    pub failure: Option<CanaryFailure>,
    pub retry_timeout_remaining_secs: Option<u64>,
    pub disposition: CanaryDisposition,
}

/// An optional, bounded observation before the first free placement of an exact canary run.
/// Counts describe a snapshot of warm Pods and other known active runs, not capacity or page cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct WarmPlacementTiming {
    pub warm_candidate_nodes: Option<u64>,
    pub idle_warm_candidate_nodes: Option<u64>,
    pub selected_warm: Option<bool>,
    pub other_active_runs_on_selected: Option<u64>,
}

/// A worker-local assignment readback. The other runs are those tracked by this worker until
/// its cleanup operation ends or is cancelled. This is neither a namespace census nor proof of drain.
/// Only counts are serialized. An unknown selected node leaves both overlap counts null.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct AssignmentOverlapSample {
    /// Time from the Job operation's start to this observation, measured by the worker.
    pub elapsed_ms: u64,
    pub tracked_other_runs: u64,
    /// Includes runs with a pending, absent or conflicting assignment.
    pub other_runs_with_unknown_assignment: u64,
    /// Distinct other tracked runs with a matching live readback, or last known between Jobs.
    /// Zero here only means none observed; it does not establish absence of overlap.
    pub other_runs_on_node_lower_bound: Option<u64>,
    /// Same count when all other tracked assignments are known, else null.
    pub other_runs_on_node: Option<u64>,
}

/// Separate readbacks, not an interval of measured co-execution. A quick or single-step Job
/// may only have terminal readback. Never infer a node from requested affinity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct AssignmentOverlapTiming {
    pub early: Option<AssignmentOverlapSample>,
    pub terminal: Option<AssignmentOverlapSample>,
}

/// The order in which one step can prepare and transfer files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StagingPhase {
    /// Initial pair preparation.
    Prestage,
    /// Optional advisory pair reader inputs (ADR 0037).
    ReaderPrestage,
    In,
    Out,
}

/// Observations of a collector Job, using the same trusted API data as the main step.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct KubernetesCollectorTiming {
    /// Offset from the beginning of this staging phase to its Job operation.
    pub start_offset_ms: u64,
    /// Includes Job submission, waiting, log drain, node lookup and deletion request.
    pub job_elapsed_ms: u64,
    pub api_wait_elapsed_ms: Option<u64>,
    pub container_wall_ms: Option<u64>,
    pub pod_timing: Option<KubernetesPodTiming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_overlap: Option<AssignmentOverlapTiming>,
    pub job_exit_code: Option<i32>,
    pub job_signal: Option<i32>,
    pub job_timed_out: Option<bool>,
    pub job_out_of_memory: Option<bool>,
    pub job_sandbox_fault: Option<bool>,
}

/// One attempted staging phase, including a no-op or failure before any collector ran.
/// Each attempt can enter at most one of the preparations, and ordinary input and output once.
/// Intervals within it overlap; these are not additional time on top of stage-in/out.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct KubernetesStageTiming {
    pub phase: StagingPhase,
    pub elapsed_ms: u64,
    /// Waiting on preparation/input-copy locks, preparation claims and prior readers of changed paths.
    pub copy_wait_ms: Option<u64>,
    /// Worker wait for placement on the run's volume, when needed.
    pub placement_wait_ms: Option<u64>,
    /// Absent when no Job operation was attempted. If the cluster returned a typed error,
    /// durations are retained but its process status and API observations remain null.
    pub collector: Option<KubernetesCollectorTiming>,
}

/// Observed phases of one Kubernetes step attempt, in order of execution. A value of zero
/// is a measurement below a millisecond. Null means the measurement is not available or the
/// phase was not attempted. The recorded phase intervals can be shorter than the total.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct KubernetesAttemptTiming {
    pub memory_limit_bytes: u64,
    pub total_elapsed_ms: u64,
    /// Worker lookup or creation of the run's volume, not actual storage attachment time.
    pub volume_elapsed_ms: Option<u64>,
    pub memory_wait_ms: Option<u64>,
    pub path_wait_ms: Option<u64>,
    /// Includes waits for transfers and the copy-in Job, when needed.
    pub stage_in_elapsed_ms: Option<u64>,
    /// Wait at the worker for the node of the run's live pods, before submitting the step Job.
    pub placement_wait_ms: Option<u64>,
    /// Inclusive main step Job operation, including API calls, logs and cleanup; excludes
    /// the preceding placement wait. This is not a container runtime measurement.
    pub job_elapsed_ms: Option<u64>,
    /// The legacy wall_ms of this attempt: from the API's post-create wait until its result.
    pub api_wait_elapsed_ms: Option<u64>,
    /// Runtime-reported container finish less start, when both timestamps exist and are ordered.
    /// Does not include waiting for a node, pulls, mounts, or log retrieval.
    pub container_wall_ms: Option<u64>,
    /// More detail for the main step's API wait, when supplied by its cluster adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod_timing: Option<KubernetesPodTiming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_warm_placement: Option<WarmPlacementTiming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_overlap: Option<AssignmentOverlapTiming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_memory_canary: Option<ReplayMemoryCanaryTiming>,
    /// Recomputed full retry budget before the main Job would be submitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_retry_timeout_remaining_secs: Option<u64>,
    /// Inclusive output transfer, if attempted.
    pub stage_out_elapsed_ms: Option<u64>,
    /// Ordered staging phases, including no-op and failed phases. Old evidence omits these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub staging: Vec<KubernetesStageTiming>,
    /// Completed input copies, including a shared pair preparation by this attempt.
    /// None when no copy completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_in_archive: Option<StageArchiveSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_out_archive: Option<StageArchiveSize>,
    /// Main step Job status, not the verdict of the step including staging.
    pub job_exit_code: Option<i32>,
    pub job_signal: Option<i32>,
    pub job_timed_out: Option<bool>,
    pub job_out_of_memory: Option<bool>,
    /// Set when a worker that took up a stopped worker's run used this attempt instead of running
    /// it again (ADR 0053). Its other fields are then those of the attempt as it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted: Option<AdoptedAttempt>,
}

/// Where an adopted attempt came from (ADR 0053).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AdoptedAttempt {
    /// `journal`: the attempt had ended and its outputs were checked, and the worker that took up
    /// the run restored them from the staging bucket against the journal's digests. `job`: its
    /// step Job was still in the cluster, and the worker followed it to its end.
    pub from: AdoptedFrom,
    /// The step Job that ran the attempt.
    pub job: String,
    /// The SHA-256 of the Job's identity: its pod spec and deadline, and the digest of its inputs.
    pub identity_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdoptedFrom {
    Journal,
    Job,
}

impl KubernetesAttemptTiming {
    /// Record only a completed input copy. Preparation and the step's own copy use the same
    /// executor codec. A later no-op must not erase the preparation's bytes.
    pub fn add_stage_in_archive(&mut self, sample: Option<StageArchiveSize>) {
        if let Some(sample) = sample {
            self.stage_in_archive = Some(match self.stage_in_archive {
                None => sample,
                Some(previous) => StageArchiveSize {
                    codec: sample.codec,
                    raw_bytes: previous.raw_bytes.saturating_add(sample.raw_bytes),
                    wire_bytes: previous.wire_bytes.saturating_add(sample.wire_bytes),
                },
            });
        }
    }

    /// A fixed set of labels. Inclusive job, API wait and container wall intervals overlap;
    /// they must not be added together.
    pub fn phase_samples(&self) -> [(&'static str, Option<u64>); 10] {
        [
            ("attempt", Some(self.total_elapsed_ms)),
            ("volume", self.volume_elapsed_ms),
            ("memory_wait", self.memory_wait_ms),
            ("path_wait", self.path_wait_ms),
            ("stage_in", self.stage_in_elapsed_ms),
            ("placement_wait", self.placement_wait_ms),
            ("job", self.job_elapsed_ms),
            ("api_wait", self.api_wait_elapsed_ms),
            ("container_wall", self.container_wall_ms),
            ("stage_out", self.stage_out_elapsed_ms),
        ]
    }
}

/// Timing evidence for a logical step. Each memory retry has its own ordered attempt.
/// Kubernetes currently supplies no trusted CPU or peak cgroup memory measurement; the
/// optional values remain null rather than translating legacy zero fields into samples.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct KubernetesStepTiming {
    pub attempts: Vec<KubernetesAttemptTiming>,
    pub cpu_ms: Option<u64>,
    pub peak_memory_bytes: Option<u64>,
}

impl KubernetesStepTiming {
    /// Preserve both attempt lists in order if a caller reruns a whole logical step.
    pub fn append_attempts(&mut self, later: Self) {
        self.attempts.extend(later.attempts);
        self.cpu_ms = self
            .cpu_ms
            .zip(later.cpu_ms)
            .map(|(a, b)| a.saturating_add(b));
        self.peak_memory_bytes = self
            .peak_memory_bytes
            .zip(later.peak_memory_bytes)
            .map(|(a, b)| a.max(b));
    }
}

/// Keep the phases of a step that could not produce an outcome, retaining the original error
/// in its chain. In particular, the worker still sees a refusal for lack of room.
#[derive(Debug)]
pub struct KubernetesTimingError {
    timing: KubernetesStepTiming,
    source: anyhow::Error,
}

impl KubernetesTimingError {
    pub fn new(source: anyhow::Error, timing: KubernetesStepTiming) -> Self {
        Self { timing, source }
    }

    pub fn timing(error: &anyhow::Error) -> Option<&KubernetesStepTiming> {
        error
            .chain()
            .find_map(|e| e.downcast_ref::<Self>().map(|e| &e.timing))
    }
}

impl std::fmt::Display for KubernetesTimingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.source, f)
    }
}

impl std::error::Error for KubernetesTimingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignment_observation_roundtrips_only_counts_and_unknowns() {
        let old = serde_json::to_value(KubernetesAttemptTiming::default()).unwrap();
        assert!(old.get("assignment_overlap").is_none());
        let mut attempt: KubernetesAttemptTiming = serde_json::from_value(old).unwrap();
        attempt.assignment_overlap = Some(AssignmentOverlapTiming {
            early: None,
            terminal: Some(AssignmentOverlapSample {
                elapsed_ms: 15,
                tracked_other_runs: 2,
                other_runs_with_unknown_assignment: 1,
                other_runs_on_node_lower_bound: Some(1),
                other_runs_on_node: None,
            }),
        });
        let json = serde_json::to_value(&attempt).unwrap();
        assert_eq!(
            json["assignment_overlap"],
            serde_json::json!({
                "early": null, "terminal": {
                    "elapsed_ms": 15, "tracked_other_runs": 2,
                    "other_runs_with_unknown_assignment": 1,
                    "other_runs_on_node_lower_bound": 1,
                    "other_runs_on_node": null
                }
            })
        );
        assert_eq!(
            serde_json::from_value::<KubernetesAttemptTiming>(json).unwrap(),
            attempt
        );
    }

    #[test]
    fn staging_evidence_is_ordered_optional_and_preserves_no_outcome() {
        let mut json = serde_json::to_value(KubernetesAttemptTiming::default()).unwrap();
        assert!(json.get("staging").is_none());
        let stages = serde_json::json!([
            {"phase":"prestage", "elapsed_ms":23, "copy_wait_ms":0, "placement_wait_ms":2,
             "collector":{"start_offset_ms":5, "job_elapsed_ms":15, "api_wait_elapsed_ms":10,
                          "container_wall_ms":1, "pod_timing":null, "job_exit_code":0,
                          "job_signal":null, "job_timed_out":false, "job_out_of_memory":false,
                          "job_sandbox_fault":false}},
            {"phase":"in", "elapsed_ms":0, "copy_wait_ms":0, "placement_wait_ms":null,
             "collector":null},
            {"phase":"out", "elapsed_ms":8, "copy_wait_ms":null, "placement_wait_ms":0,
             "collector":{"start_offset_ms":1, "job_elapsed_ms":7, "api_wait_elapsed_ms":null,
                          "container_wall_ms":null, "pod_timing":null, "job_exit_code":null,
                          "job_signal":null, "job_timed_out":null, "job_out_of_memory":null,
                          "job_sandbox_fault":null}}
        ]);
        json["staging"] = stages.clone();
        let attempt: KubernetesAttemptTiming = serde_json::from_value(json).unwrap();
        let roundtrip = serde_json::to_value(attempt).unwrap();
        assert_eq!(roundtrip["staging"], stages);
        // Reader prep is distinct from initial prep; the same old fields round-trip unchanged.
        let mut reader = roundtrip;
        reader["staging"][0]["phase"] = serde_json::json!("reader_prestage");
        let observed: KubernetesAttemptTiming = serde_json::from_value(reader.clone()).unwrap();
        assert_eq!(observed.staging[0].phase, StagingPhase::ReaderPrestage);
        assert_eq!(serde_json::to_value(observed).unwrap(), reader);
    }

    #[test]
    fn stage_in_samples_keep_completed_batch_and_step_transfers() {
        use crate::wire::Codec;
        let mut timing = KubernetesAttemptTiming::default();
        timing.add_stage_in_archive(None);
        assert!(timing.stage_in_archive.is_none());
        let sample = |raw_bytes, wire_bytes| StageArchiveSize {
            codec: Codec::Gzip1,
            raw_bytes,
            wire_bytes,
        };
        timing.add_stage_in_archive(Some(sample(10, 5)));
        timing.add_stage_in_archive(None);
        assert_eq!(timing.stage_in_archive, Some(sample(10, 5)));
        timing.add_stage_in_archive(Some(sample(20, 7)));
        assert_eq!(timing.stage_in_archive, Some(sample(30, 12)));
    }

    #[test]
    fn timing_errors_keep_the_original_error_and_its_display() {
        let cause = std::io::Error::other("the cluster refused the Job");
        let error: anyhow::Error = KubernetesTimingError::new(
            cause.into(),
            KubernetesStepTiming {
                attempts: vec![KubernetesAttemptTiming {
                    volume_elapsed_ms: Some(2),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .into();
        assert_eq!(error.to_string(), "the cluster refused the Job");
        assert!(error.chain().any(|e| e.is::<std::io::Error>()));
        let timing = KubernetesTimingError::timing(&error).unwrap();
        assert_eq!(timing.attempts[0].volume_elapsed_ms, Some(2));
    }

    #[test]
    fn attempt_lists_remain_ordered_and_missing_resource_samples_remain_null() {
        let mut first = KubernetesStepTiming {
            attempts: vec![KubernetesAttemptTiming {
                memory_limit_bytes: 1,
                ..Default::default()
            }],
            cpu_ms: Some(1),
            peak_memory_bytes: Some(2),
        };
        first.append_attempts(KubernetesStepTiming {
            attempts: vec![KubernetesAttemptTiming {
                memory_limit_bytes: 2,
                ..Default::default()
            }],
            ..Default::default()
        });
        assert_eq!(
            first
                .attempts
                .iter()
                .map(|a| a.memory_limit_bytes)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        let json = serde_json::to_value(first).unwrap();
        assert!(json["cpu_ms"].is_null());
        assert!(json["peak_memory_bytes"].is_null());
        assert!(json["attempts"][0]["stage_out_elapsed_ms"].is_null());
    }
}
