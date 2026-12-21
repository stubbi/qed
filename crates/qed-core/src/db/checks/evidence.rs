//! A private export check's own sealed verification and the log entry that commits to it.
//! A client can follow the entry to a signed head using the public log.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::attestation::{self, Attestation};
use crate::export_check::{Request, Subject, Target, Visibility};
use crate::log;
use crate::module::is_sha256;
use crate::run::{RunResult, StepKind, StepVerdict};

#[derive(Debug, Serialize, schemars::JsonSchema, sqlx::FromRow)]
#[schemars(rename = "CheckEvidence")]
pub struct Evidence {
    pub check_id: Uuid,
    pub verification_id: Uuid,
    pub attestation_sha256: String,
    pub attestation: Value,
    pub log_seq: i64,
    pub entry_sha256: String,
    pub prev: String,
}

#[derive(sqlx::FromRow)]
struct Record {
    #[sqlx(flatten)]
    evidence: Evidence,
    #[sqlx(json)]
    request: Request,
    run_id: Uuid,
    environment_id: String,
    outcome: String,
    export_sha256: String,
    source_sha256: Option<String>,
    subject_sha256: String,
    logged_sha256: String,
    previous_entry: Option<String>,
}

/// Read under the same owner and environment grant as the check. A reused answer has no
/// seal of its own. Never follow its pointer to a different check's private verification.
pub async fn get(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    environments: &[String],
) -> Result<Option<Evidence>> {
    let Some(row) = sqlx::query_as::<_, Record>(
        "select c.id as check_id, c.request, c.run_id, c.environment_id, c.outcome,
                c.export_sha256, c.source_sha256, v.id as verification_id, v.subject_sha256,
                v.attestation, v.attestation_sha256, l.attestation_sha256 as logged_sha256,
                l.seq as log_seq, l.entry_sha256, l.prev, p.entry_sha256 as previous_entry
         from export_checks c
         join runs r on r.id = c.run_id and r.verification_id = c.verification_id
             and r.owner_id = c.owner_id and r.job_id = c.job_id and r.visibility = 'private'
             and r.kind = 'export' and r.runner = 'qed' and r.state = 'finished'
             and r.environment_id = c.environment_id and r.result = c.outcome
         join verifications v on v.id = c.verification_id and v.run_id = r.id
             and v.owner_id = c.owner_id and v.visibility = 'private'
             and v.kind = 'export' and v.runner = 'qed' and v.subject_sha256 = r.subject_sha256
             and v.environment_id = c.environment_id and v.result = c.outcome
         join log_entries l on l.verification_id = v.id
         left join log_entries p on p.seq = l.seq - 1
         where c.id = $1 and c.owner_id = $2 and c.environment_id = any($3)
             and c.visibility = 'private' and c.state = 'ended'
             and c.outcome in ('pass', 'fail', 'fault')",
    )
    .bind(id)
    .bind(owner)
    .bind(environments)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    row.validate(owner)?;
    Ok(Some(row.evidence))
}

impl Record {
    fn validate(&self, owner: Uuid) -> Result<()> {
        let e = &self.evidence;
        let req = &self.request;
        let a = Attestation::deserialize(&e.attestation)?;
        // A typed reader can drop unknown JSON fields. Never return bytes outside the seal.
        ensure!(
            a.schema == attestation::SCHEMA
                && a.check_seal()
                && a.attestation_sha256 == e.attestation_sha256
                && serde_json::to_value(&a)? == e.attestation
                && a.claim.result == RunResult::of_steps(&a.steps)
                && a.claim.result.as_str() == self.outcome,
            "invalid export verification seal or result"
        );
        let challenge = matches!(req.subject, Subject::Challenge { .. });
        ensure!(
            !challenge || req.private_challenge().is_some(),
            "invalid challenge scope"
        );
        validate_steps(&a)?;
        let check = a
            .export_check
            .as_ref()
            .context("missing export check record")?;
        ensure!(
            check.check == e.check_id.to_string()
                && check.via == req.via.as_str()
                && check.kernel_time == req.kernel_time.as_str()
                && (!req.fresh || check.reused.is_empty())
                && a.run.runner == "qed"
                && a.run.run_id == self.run_id.to_string()
                && a.environment.id == self.environment_id
                && a.subject.digest()? == self.subject_sha256,
            "verification does not belong to this export check"
        );
        let attestation::Subject::Export(s) = &a.subject else {
            anyhow::bail!("verification is not of a submitted export");
        };
        ensure!(
            req.owner == owner
                && req.environment == self.environment_id
                && req.visibility == Visibility::Private
                && s.visibility == req.visibility
                && s.submitted == req.export
                && s.submitted.sha256 == self.export_sha256
                && s.source == req.source
                && s.source.as_ref().map(|f| &f.sha256) == self.source_sha256.as_ref()
                && s.module == req.module
                && s.namespace == req.namespace
                && s.imports == req.imports
                && s.asks == req.subject,
            "sealed export inputs differ from the request"
        );
        validate_pair(&s.asks, s.target_sha256.as_deref(), &a.claim)?;
        let seq = u64::try_from(e.log_seq)?;
        let prev = if seq == 1 {
            log::GENESIS
        } else {
            self.previous_entry
                .as_deref()
                .context("missing previous log entry")?
        };
        ensure!(
            seq > 0
                && prev == e.prev
                && is_sha256(prev)
                && self.logged_sha256 == e.attestation_sha256
                && log::entry_sha256(seq, prev, &e.attestation_sha256) == e.entry_sha256,
            "invalid export verification log entry"
        );
        Ok(())
    }
}

/// Check the claim against the sealed steps. The caller must also compare the kernel set
/// to the profile it trusts for the pinned environment.
fn validate_steps(a: &Attestation) -> Result<()> {
    let mut kernels = std::collections::BTreeMap::new();
    let mut counted = 0;
    let mut analyses = 0;
    let mut advisory_none = 0;
    for step in &a.steps {
        if step.kind == StepKind::Analyze && step.counts {
            ensure!(
                a.claim.result != RunResult::Pass || step.verdict == StepVerdict::Ok,
                "analysis did not accept a passing check"
            );
            analyses += 1;
        }
        if step.kind == StepKind::Kernel {
            // The worker records an unavailable advisory path as a non-counting kernel fault.
            // It must still occur exactly once in the claim if present.
            let no_advisory = step.name == "advisory:none"
                && !step.counts
                && step.verdict == StepVerdict::Fault
                && a.export_check
                    .as_ref()
                    .is_some_and(|c| c.advisory == "none");
            let named = step
                .name
                .strip_prefix("kernel:")
                .is_some_and(|s| !s.is_empty());
            ensure!(
                (named || no_advisory) && kernels.insert(step.name.clone(), step.verdict).is_none(),
                "invalid or repeated kernel step"
            );
            if no_advisory {
                advisory_none += 1;
            }
            if step.counts {
                ensure!(
                    a.claim.result != RunResult::Pass || step.verdict == StepVerdict::Ok,
                    "counted kernel did not accept a passing check"
                );
                counted += 1;
            }
        }
    }
    ensure!(
        kernels == a.claim.kernels,
        "claimed kernels differ from recorded steps"
    );
    ensure!(
        advisory_none
            == usize::from(
                a.export_check
                    .as_ref()
                    .is_some_and(|c| c.advisory == "none"),
            ),
        "advisory:none does not match the recorded advisory mode"
    );
    if a.claim.result == RunResult::Pass {
        ensure!(
            analyses == 1 && counted > 0,
            "missing analysis or counted kernels"
        );
        if let attestation::Subject::Export(s) = &a.subject
            && matches!(s.asks, Subject::Challenge { .. })
        {
            // A challenge seal attests only to well-formed statements. Never
            // expose one as an unconditional theorem or a pair result.
            ensure!(
                a.claim.conditional
                    && s.target_sha256.is_none()
                    && a.claim.target.is_none()
                    && a.claim.theorem.is_none()
                    && a.claim.polarity.is_none()
                    && a.claim.axioms.iter().any(|ax| ax == "sorryAx")
                    && a.claim
                        .axioms
                        .iter()
                        .all(|ax| ax == "sorryAx" || crate::read::is_standard_axiom(ax))
                    && counted == 2
                    && crate::registry_entries::RunFacts::of(a).is_ok(),
                "invalid challenge evidence"
            );
        } else {
            ensure!(
                !a.claim.conditional
                    && a.claim
                        .axioms
                        .iter()
                        .all(|ax| crate::read::is_standard_axiom(ax)),
                "a passing proof needs only standard axioms"
            );
        }
    }
    Ok(())
}

// An analysis failure may have no theorem or resolved target. A passing pair must have both.
fn validate_pair(
    subject: &Subject,
    digest: Option<&str>,
    claim: &attestation::Claim,
) -> Result<()> {
    let Subject::Pair {
        target, expected, ..
    } = subject
    else {
        return Ok(());
    };
    if claim.result != RunResult::Pass {
        return Ok(());
    }
    let hash = digest.context("missing target digest")?;
    let name = claim.target.as_deref().context("missing target name")?;
    ensure!(
        is_sha256(hash)
            && !name.is_empty()
            && match target {
                Target::Library { name: requested } => name == requested,
                Target::Statement { entry_sha256 } => hash == entry_sha256,
            }
            && claim.theorem.as_ref().is_some_and(|t| expected.contains(t))
            && matches!(claim.polarity.as_deref(), Some("proof" | "disproof")),
        "the verified claim does not match the requested pair"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_valid_seal_alone_cannot_turn_analysis_or_a_repeated_kernel_into_a_pass() {
        let mut a = attestation::tests::sample();
        let kernel = a.steps[0].clone();
        a.steps[0].kind = StepKind::Analyze;
        a.steps[0].name = "analyze".into();
        a.claim.kernels.clear();
        let analysis = a.clone().seal().unwrap();
        assert!(analysis.check_seal());
        assert!(validate_steps(&analysis).is_err());
        a.steps.push(kernel.clone());
        assert!(validate_steps(&a).is_err());
        a.claim.kernels.insert(kernel.name.clone(), kernel.verdict);
        assert!(validate_steps(&a).is_ok());
        a.steps[0].verdict = StepVerdict::NotApplicable;
        assert!(validate_steps(&a).is_err());
        a.steps[0].verdict = StepVerdict::Ok;
        a.steps[1].counts = false;
        assert!(validate_steps(&a).is_err());
        a.steps[1].counts = true;
        a.steps.push(kernel);
        assert!(validate_steps(&a).is_err());
        a.steps[2].name = "kernel:other".into();
        a.steps[2].verdict = StepVerdict::NotApplicable;
        a.claim
            .kernels
            .insert(a.steps[2].name.clone(), StepVerdict::NotApplicable);
        assert!(validate_steps(&a).is_err());
        a.steps[2].counts = false;
        assert!(validate_steps(&a).is_ok());
    }

    #[test]
    fn the_missing_advisory_step_is_only_an_uncounted_fault_in_mode_none() {
        let mut a = attestation::tests::sample();
        // This is a fault so a counted fault would otherwise pass step validation.
        a.claim.result = RunResult::Fault;
        let s = &mut a.steps[0];
        s.name = "advisory:none".into();
        s.kind = StepKind::Kernel;
        s.verdict = StepVerdict::Fault;
        s.counts = false;
        a.claim.kernels.insert(s.name.clone(), s.verdict);
        assert!(validate_steps(&a).is_err());
        a.export_check = Some(attestation::ExportCheckRecord {
            check: Uuid::nil().to_string(),
            via: "rest".into(),
            kernel_time: "check".into(),
            attempts: vec![],
            advisory: "none".into(),
            counted_result: "at_seal".into(),
            reused: vec![],
        });
        assert!(validate_steps(&a).is_ok());

        // Re-sealing cannot hide the mandatory evidence that the advisory path was unavailable.
        let mut omitted = a.clone();
        omitted.steps.remove(0);
        omitted.claim.kernels.remove("advisory:none");
        let omitted = omitted.seal().unwrap();
        assert!(omitted.check_seal());
        assert!(validate_steps(&omitted).is_err());

        a.steps[0].counts = true;
        assert!(validate_steps(&a).is_err());
        a.steps[0].counts = false;
        a.steps[0].verdict = StepVerdict::Ok;
        a.claim
            .kernels
            .insert("advisory:none".into(), StepVerdict::Ok);
        assert!(validate_steps(&a).is_err());
        a.steps[0].verdict = StepVerdict::Fault;
        a.claim
            .kernels
            .insert("advisory:none".into(), StepVerdict::Fault);
        a.export_check.as_mut().unwrap().advisory = "full".into();
        assert!(validate_steps(&a).is_err());
    }

    #[test]
    fn a_passing_pair_names_the_requested_target_and_an_expected_theorem() {
        let mut claim = attestation::tests::sample().claim;
        let digest = "d".repeat(64);
        let pair = |target| Subject::Pair {
            target,
            expected: vec!["Cat.solution".into()],
            style: "statement".into(),
        };
        let library = pair(Target::Library {
            name: "Cat.S_x.main".into(),
        });
        let statement = pair(Target::Statement {
            entry_sha256: digest.clone(),
        });
        assert!(validate_pair(&library, Some(&digest), &claim).is_ok());
        assert!(validate_pair(&library, None, &claim).is_err());
        assert!(validate_pair(&statement, Some(&digest), &claim).is_ok());
        assert!(validate_pair(&statement, Some(&"e".repeat(64)), &claim).is_err());
        claim.target = Some("Other.main".into());
        assert!(validate_pair(&library, Some(&digest), &claim).is_err());
        claim.theorem = Some("Other.solution".into());
        assert!(validate_pair(&statement, Some(&digest), &claim).is_err());
        claim.result = RunResult::Fail;
        assert!(validate_pair(&library, None, &claim).is_ok());
    }
}
