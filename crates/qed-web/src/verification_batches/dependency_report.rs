//! Exact canonical dependency report bytes named by one owner-scoped sealed attempt.
//! This is evidence retrieval, never a coverage, admission or listing decision.

use std::time::Duration;

use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use futures::StreamExt;
use qed_core::{
    attestation::{Attestation, DEPENDENCY_BASE_CAPTURE_STEP, SCHEMA, Subject},
    blob::{self, BlobStore},
    canonical,
    db::verification_batches as db,
    module::is_sha256,
    run::{RunResult, StepKind, StepRecord, StepVerdict},
};
use serde_json::{Value, json};
use tokio::sync::OwnedSemaphorePermit;
use uuid::Uuid;

use crate::{api::ApiError, state::Shared};

const TRIAL_STEP: &str = "capture:dependency-trial";
const BASE_SCHEMA: &str = "qed.ordinary-pair-dependency-capture/v1";
const TRIAL_SCHEMA: &str = "qed.ordinary-pair-dependency-trial/v1";
const BUNDLE_SCHEMA: &str = "qed.ordinary-pair-dependency-bundle/v1";
const MAX_REPORT_BYTES: u64 = 32 << 20;
const READ_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn missing() -> ApiError {
    ApiError::not_found(
        "QED could not find this dependency report.",
        "Use the exact verification ID of a report from a batch this client submitted.",
    )
}

#[derive(Clone, Copy)]
enum Kind {
    Base,
    Trial,
}

struct Report {
    att: Attestation,
    kind: Kind,
    step: usize,
    sha256: String,
    bytes: u64,
    bundle_sha256: String,
}

fn digest(step: &StepRecord, key: &str) -> Option<String> {
    step.outputs
        .get(key)?
        .as_str()
        .filter(|s| is_sha256(s))
        .map(str::to_owned)
}

fn exact_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| !id.is_nil() && id.to_string() == value)
}

fn trusted_step(step: &StepRecord, kind: StepKind, command: &str) -> bool {
    step.counts
        && step.kind == kind
        && step.sandbox == "trusted"
        && step.command == ["qed-verify", command]
        && step.signal.is_none()
}

impl Report {
    /// The caller has already used the authenticated private batch lookup.
    /// Never accept a blob address from a query or from a different step.
    fn locate(evidence: db::Evidence, verification: Uuid, item: Uuid) -> Option<Self> {
        let att: Attestation = serde_json::from_value(evidence.attestation).ok()?;
        let Subject::Pair(pair) = &att.subject else {
            return None;
        };
        if evidence.verification_id != verification
            || verification.is_nil()
            || att.schema != SCHEMA
            || !att.check_seal()
            || att.attestation_sha256 != evidence.attestation_sha256
            || att.run.runner != "qed"
            || att.run.operated_by != "qed"
            || !exact_uuid(&att.run.run_id)
            || pair.source != "verification-requests"
            || pair.external_id != item.to_string()
            || RunResult::of_steps(&att.steps) != att.claim.result
        {
            return None;
        }
        let mut reports =
            att.steps.iter().enumerate().filter(|(_, s)| {
                matches!(s.name.as_str(), DEPENDENCY_BASE_CAPTURE_STEP | TRIAL_STEP)
            });
        let (index, step) = reports.next()?;
        let seal = att.steps.last()?;
        if reports.next().is_some()
            || index.checked_add(2)? != att.steps.len()
            || !att
                .steps
                .iter()
                .enumerate()
                .all(|(i, s)| s.idx as usize == i)
            || seal.name != "seal"
            || !trusted_step(seal, StepKind::Seal, "seal")
            || seal.verdict != StepVerdict::Ok
            || seal.exit_code != Some(0)
        {
            return None;
        }
        let sha256 = digest(step, "check_report_sha256")?;
        let bundle_sha256 = digest(step, "bundle_sha256")?;
        let bytes = step
            .outputs
            .get("check_report_bytes")?
            .as_u64()
            .filter(|n| (1..=MAX_REPORT_BYTES).contains(n))?;
        let kind = if step.name == DEPENDENCY_BASE_CAPTURE_STEP {
            if att.research_dependency.is_some()
                || att.claim.result != RunResult::Pass
                || !trusted_step(step, StepKind::Analyze, "capture-dependency-base")
                || step.verdict != StepVerdict::Ok
                || step.exit_code != Some(0)
                || step.outputs.get("parts")?.as_array()?.len() != 2
            {
                return None;
            }
            Kind::Base
        } else {
            let marker = att.research_dependency.as_ref()?;
            let completed = step.outputs.get("completed")?.as_bool()?;
            if !marker.valid()
                || marker.bundle_sha256 != bundle_sha256
                || marker.check_report_sha256 != sha256
                || !trusted_step(step, StepKind::Analyze, "capture-dependency-trial")
                || completed != (att.claim.result == RunResult::Pass)
                || step.verdict
                    != if completed {
                        StepVerdict::Ok
                    } else {
                        StepVerdict::Fault
                    }
                || step.exit_code != Some(if completed { 0 } else { 1 })
                || !matches!(step.outputs.get("mode")?.as_str()?, "full" | "incremental")
                || !exact_uuid(step.outputs.get("base_verification")?.as_str()?)
                || digest(step, "base_check_report_sha256").is_none()
            {
                return None;
            }
            Kind::Trial
        };
        Some(Self {
            att,
            kind,
            step: index,
            sha256,
            bytes,
            bundle_sha256,
        })
    }

    /// Validate the actual as-stored canonical bytes and their bindings. The
    /// nested measured evidence remains the owner's report; this does not
    /// validate its admission or proof semantics.
    fn matches(&self, bytes: &[u8]) -> Option<()> {
        let report: Value = serde_json::from_slice(bytes).ok()?;
        let fields = report.as_object()?;
        let step = self.att.steps.get(self.step)?;
        let hashes = self
            .att
            .steps
            .get(..self.step)?
            .iter()
            .map(canonical::sha256_of_serializable)
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        if report.get("run_id")?.as_str()? != self.att.run.run_id
            || report.get("preceding_step_sha256")? != &json!(hashes)
            || canonical::to_vec(&report).ok()? != bytes
        {
            return None;
        }
        let schema = report.get("schema")?.as_str()?;
        match self.kind {
            Kind::Base => {
                let bundle = report.get("bundle")?;
                if schema != BASE_SCHEMA
                    || fields.len() != 8
                    || bundle.get("schema")?.as_str()? != BUNDLE_SCHEMA
                    || canonical::sha256_of(bundle).ok()? != self.bundle_sha256
                    || bundle.get("parts")? != step.outputs.get("parts")?
                    || !is_sha256(bundle.get("pair_input_sha256")?.as_str()?)
                    || !is_sha256(bundle.get("environment_sha256")?.as_str()?)
                    || bundle.get("reference_sha256")?.as_str()?
                        != self.att.evidence.reference_sha256
                    || report.get("image")?.as_str()? != step.image
                    || report.get("fresh")?.as_array()?.len() != 2
                    || report.get("modules")?.as_array()?.len() != 4
                    || !report.get("axioms")?.is_object()
                {
                    return None;
                }
            }
            Kind::Trial => {
                let completed = step.outputs.get("completed")?.as_bool()?;
                let views = report.get("views")?.as_array()?;
                let declarations = report.get("fresh_declarations")?.as_array()?;
                if schema != TRIAL_SCHEMA
                    || fields.len() != 13
                    || report.get("bundle_sha256")?.as_str()? != self.bundle_sha256
                    || !is_sha256(report.get("input_sha256")?.as_str()?)
                    || !report.get("base_inclusion")?.is_object()
                    || report.get("reason")?.as_str()? != step.reason
                    || [
                        "mode",
                        "base_verification",
                        "base_check_report_sha256",
                        "completed",
                    ]
                    .iter()
                    .any(|key| report.get(*key) != step.outputs.get(*key))
                    || if completed {
                        views.len() != 4 || declarations.len() != 2
                    } else {
                        views.len() > 4 || !declarations.is_empty()
                    }
                {
                    return None;
                }
            }
        }
        Some(())
    }
}

/// Hold the single report allocation slot until the response bytes and any
/// slices of them are gone. Hyper may keep a response's bytes after polling
/// the body; tying the permit to the Bytes owner bounds that lifetime too.
struct ReportBytes {
    bytes: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for ReportBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

async fn read(blobs: &dyn BlobStore, report: &Report) -> anyhow::Result<Vec<u8>> {
    let mut stream = blob::checked(
        blobs.stream(&report.sha256).await?,
        report.sha256.clone(),
        report.bytes,
    );
    let mut bytes = Vec::with_capacity(report.bytes as usize);
    while let Some(chunk) = stream.next().await {
        bytes.extend(chunk?);
    }
    anyhow::ensure!(
        bytes.len() as u64 == report.bytes,
        "dependency report length differs"
    );
    Ok(bytes)
}

pub(super) async fn response(
    state: &Shared,
    evidence: db::Evidence,
    verification: Uuid,
    item: Uuid,
) -> Result<Response, ApiError> {
    let report = Report::locate(evidence, verification, item).ok_or_else(missing)?;
    let blobs = state.blobs.as_ref().ok_or_else(missing)?;
    // An invalid or unowned report cannot take a download slot. This is
    // separate from the compiled-module download limit because a report is
    // fully authenticated and canonicalized before any bytes leave the server.
    let permit = state
        .dependency_report_slot
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            let mut e = ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "dependency_report_busy",
                "QED is reading another dependency report.",
                "Retry after a short delay.",
            );
            e.header("retry-after", "2".into());
            e
        })?;
    let bytes = tokio::time::timeout(READ_TIMEOUT, read(blobs.as_ref(), &report))
        .await
        .map_err(|_| missing())?
        .map_err(|_| missing())?;
    let sha = HeaderValue::from_str(&report.sha256).map_err(|_| missing())?;
    let length = HeaderValue::from(report.bytes);
    // Parsing and canonicalizing a bounded report is CPU work. Keep the
    // permit inside the task even if its requester disconnects.
    let checked = tokio::task::spawn_blocking(move || {
        report.matches(&bytes)?;
        Some(ReportBytes {
            bytes,
            _permit: permit,
        })
    })
    .await
    .map_err(|_| missing())?
    .ok_or_else(missing)?;
    let mut response = Response::new(Body::from(Bytes::from_owner(checked)));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"dependency-report.json\""),
    );
    headers.insert(header::CONTENT_LENGTH, length);
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert("x-qed-sha256", sha);
    Ok(response)
}
