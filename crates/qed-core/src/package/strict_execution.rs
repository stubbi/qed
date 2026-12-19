//! Shared sealed execution evidence. The verifier measures the actual Job/Pod;
//! the registry reader independently checks the exact recorded terminal binding.
use crate::run::{StepRecord, StepVerdict};
use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};

/// Evidence only from an exact terminal owned main-step Pod and admitted Job readback.
/// Raw names, UIDs and container spec values are represented by digests.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StrictDependencyReadback {
    pub schema: String,
    pub submitted_job_spec_sha256: String,
    pub admitted_job_spec_sha256: String,
    pub final_job_spec_sha256: String,
    pub pod_spec_sha256: String,
    pub pod_labels_sha256: String,
    pub job_uid_sha256: String,
    pub pod_uid_sha256: String,
    pub terminal_status_sha256: String,
    pub image: String,
    pub image_id: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
}

impl StrictDependencyReadback {
    pub const SCHEMA: &'static str = "qed.strict-dependency-job-readback/v1";

    /// Exact QED repository, optionally with its canonical release tag, and an immutable digest.
    pub fn pinned_digest(image: &str) -> Option<&str> {
        let (repository, digest) = image.rsplit_once("@sha256:")?;
        if !crate::module::is_sha256(digest) {
            return None;
        }
        const REPO: &str = "ghcr.io/stubbi/qed-verify";
        if repository != REPO {
            let tag = repository.strip_prefix(REPO)?.strip_prefix(":main-")?;
            let (stamp, revision) = tag.split_once('-')?;
            if stamp.len() != 14
                || !stamp.bytes().all(|byte| byte.is_ascii_digit())
                || revision.len() != 7
                || !revision
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            {
                return None;
            }
        }
        Some(digest)
    }

    /// The runtime image identity must identify the same immutable digest. It may omit the
    /// release tag. Do not infer a platform-manifest or config-digest equivalence.
    pub fn image_matches(image: &str, image_id: &str) -> bool {
        let Some(pin) = Self::pinned_digest(image) else {
            return false;
        };
        let reference = image_id
            .strip_prefix("docker-pullable://")
            .unwrap_or(image_id);
        Self::pinned_digest(reference) == Some(pin)
            || image_id.strip_prefix("sha256:") == Some(pin)
            || image_id.strip_prefix("containerd://sha256:") == Some(pin)
    }

    pub fn matches(&self, image: &str, exit_code: Option<i32>, signal: Option<i32>) -> bool {
        self.schema == Self::SCHEMA
            && self.image == image
            && Self::image_matches(image, &self.image_id)
            && self.exit_code == exit_code
            && self.signal == signal
            && self.job_uid_sha256 != self.pod_uid_sha256
            && [
                &self.submitted_job_spec_sha256,
                &self.admitted_job_spec_sha256,
                &self.final_job_spec_sha256,
                &self.pod_spec_sha256,
                &self.pod_labels_sha256,
                &self.job_uid_sha256,
                &self.pod_uid_sha256,
                &self.terminal_status_sha256,
            ]
            .iter()
            .all(|s| crate::module::is_sha256(s))
    }
}

#[derive(Deserialize)]
struct Attempt {
    job_elapsed_ms: Option<u64>,
    job_exit_code: Option<i32>,
    job_signal: Option<i32>,
    job_timed_out: Option<bool>,
    pod_timing: Option<Pod>,
}
#[derive(Deserialize)]
struct Pod {
    strict_dependency_readback: Option<StrictDependencyReadback>,
}
#[derive(Deserialize)]
struct Timing {
    attempts: Vec<Attempt>,
}

/// Check the exact image, terminal result, and measured readback of every
/// actually dispatched Job. Intended command metadata alone is not sufficient.
pub fn sealed_strict_execution(step: &StepRecord, image: &str) -> anyhow::Result<()> {
    ensure!(
        step.image == image
            && step.sandbox == "job:gvisor-qed"
            && step.exit_code == Some(0)
            && step.signal.is_none()
            && step.verdict == StepVerdict::Ok,
        "required isolated step {} did not succeed in the exact image",
        step.name
    );
    let timing: Timing = serde_json::from_value(
        step.outputs
            .get("kubernetes_timing")
            .cloned()
            .context("required actual Kubernetes timing is missing")?,
    )?;
    let attempts: Vec<_> = timing
        .attempts
        .iter()
        .filter(|a| a.job_elapsed_ms.is_some())
        .collect();
    let last = attempts
        .last()
        .context("required isolated step has no actual dispatched Job")?;
    ensure!(
        last.job_exit_code == step.exit_code
            && last.job_signal == step.signal
            && last.job_timed_out == Some(false)
            && attempts.iter().all(|a| a
                .pod_timing
                .as_ref()
                .and_then(|p| p.strict_dependency_readback.as_ref())
                .is_some_and(|r| r.matches(image, a.job_exit_code, a.job_signal))),
        "required isolated step {} has no matching actual strict Job/Pod evidence",
        step.name
    );
    Ok(())
}
