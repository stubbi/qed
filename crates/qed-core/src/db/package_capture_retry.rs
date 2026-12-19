//! Durable recovery of a failed public package capture. This ledger records
//! operational attempts only; every recapture uses the existing ordinary verifier.
//!
//! A capture the capture policy refused (`crate::refusal::CAPTURE_POLICY`) is refused again for
//! the same source, inputs and build profile, so its row ends `refused` with the verifier it was
//! refused under. No recapture of it is scheduled under that verifier; under another, one is.

use crate::{
    db::registry::CandidateInput,
    module::is_sha256,
    package::{RegistryPolicy, RegistrySourceRule},
    project::ProjectClaim,
};
use anyhow::ensure;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

const MAX_RETRIES: i32 = 2;
const BACKOFF_SECS: i64 = 300;
// The worker bounds capture storage to 1800s. Leave a grace interval for
// post-upload bookkeeping before treating an unfinished marker as interrupted.
const MATERIALIZATION_SECS: i64 = 2100;
const MAX_TICK: i64 = 4;

#[derive(Clone, Copy)]
pub struct RetryProfile<'a> {
    pub policy: &'a RegistryPolicy,
    pub profile_sha256: &'a str,
    /// The verifier the worker runs (`qed_worker::refusal::verifier`): what a refusal is recorded
    /// under, and what a refused row is compared with.
    pub verifier: &'a str,
}
impl RetryProfile<'_> {
    fn validate(&self) -> anyhow::Result<()> {
        ensure!(is_sha256(self.profile_sha256), "invalid recapture profile");
        ensure!(is_sha256(self.verifier), "invalid recapture verifier");
        Ok(())
    }
}

pub struct CaptureAttempt<'a> {
    pub input: CandidateInput,
    pub verification_id: Uuid,
    pub job_id: Uuid,
    pub environment: &'a str,
    pub rule: &'a RegistrySourceRule,
    /// True if independently checked capture bytes exist in the local run.
    pub materializing: bool,
    /// True if the capture step is a refusal by the capture policy (`crate::refusal::of_step`).
    pub refused: bool,
}

/// Called in the transaction recording the passing proof, before completing
/// its queue job. The candidate, proof and reviewed entitlement must still be
/// public and exact. Independent sweeps never reset a spent retry budget.
pub async fn record_attempt(
    conn: &mut PgConnection,
    profile: RetryProfile<'_>,
    attempt: CaptureAttempt<'_>,
) -> anyhow::Result<Option<Uuid>> {
    profile.validate()?;
    let review = attempt.rule.review_sha256()?;
    ensure!(
        profile.policy.review_digests.contains(&review),
        "recapture requires a current reviewed source"
    );
    let claim = ProjectClaim::repository_at(
        &format!("https://{}", attempt.rule.repository),
        (!attempt.rule.subdirectory.is_empty()).then_some(attempt.rule.subdirectory.as_str()),
    )?;
    let (state, outcome, delay) = if attempt.materializing {
        ("materializing", "uploading", MATERIALIZATION_SECS)
    } else if attempt.refused {
        ("refused", "refused", 0)
    } else {
        ("retry_due", "capture_fault", BACKOFF_SECS)
    };
    Ok(sqlx::query_scalar(
        "insert into registry_package_capture_retries(candidate_id,input_generation,environment_id,policy_sha256,review_sha256,store_id,profile_sha256,project_key,commit,licence,verification_id,state,last_outcome,due_at,refused_under)
        select $1,$2,$3,$4,$5,$6,$7,r.project_key,r.commit,$10,$11,$13,$14,clock_timestamp()+make_interval(secs=>$15),case when $13='refused' then $17 end
        from registry_package_public_runs r
        join verifications v on v.id=r.verification_id and v.candidate_id=$1 and v.candidate_input_generation=$2 and v.environment_id=$3
        join runs n on n.id=r.run_id and n.job_id=$12
        join candidates c on c.id=$1 and c.input_generation=$2 and c.state not in ('skipped','parked')
        join projects p on p.id=c.project_id and p.licence=$10
        join registry_package_active_policy a on a.singleton and a.enabled and a.source_policy_sha256=$4 and a.store_id=$6 and $5=any(a.source_review_sha256) and a.signing_key_sha256=$16
        where r.verification_id=$11 and r.project_key=$8 and r.commit=$9 and v.attestation->'claim'->>'conditional'='false'
          and exists(select 1 from jsonb_array_elements(v.attestation->'steps') s where s->>'name'='capture:registry-package' and s->>'counts'='false'
             and s->>'verdict'=case when $13='materializing' then 'ok' else 'fault' end
             and ($13<>'refused' or s->'outputs'->>'refusal_policy' is not null))
        on conflict(candidate_id,input_generation,environment_id,policy_sha256,review_sha256,store_id,profile_sha256)
        do update set verification_id=excluded.verification_id,state=excluded.state,last_outcome=excluded.last_outcome,due_at=excluded.due_at,refused_under=excluded.refused_under,retry_job_id=null,updated_at=clock_timestamp()
        where (registry_package_capture_retries.state in ('materializing','retry_due','recapture_queued')
          or (registry_package_capture_retries.state='exhausted' and excluded.state='materializing' and registry_package_capture_retries.verification_id<>excluded.verification_id)
          or (registry_package_capture_retries.state='refused' and registry_package_capture_retries.verification_id<>excluded.verification_id
            and (excluded.state='materializing' or registry_package_capture_retries.refused_under is distinct from $17)))
          and (registry_package_capture_retries.retry_job_id is null or registry_package_capture_retries.retry_job_id=$12)
        returning id")
        .bind(attempt.input.id).bind(attempt.input.generation).bind(attempt.environment)
        .bind(&profile.policy.policy_sha256).bind(review).bind(&profile.policy.store_sha256)
        .bind(profile.profile_sha256).bind(claim.key()).bind(&attempt.rule.commit).bind(&attempt.rule.licence)
        .bind(attempt.verification_id).bind(attempt.job_id).bind(state).bind(outcome).bind(delay as f64)
        .bind(crate::sha256_hex(profile.policy.log_key.as_bytes()))
        .bind(profile.verifier)
        .fetch_optional(conn).await?)
}

/// Storage success requires an exact durable pending capture row. An absent
/// breadcrumb cannot be turned into a captured state by an optimistic caller.
pub async fn finish_attempt(
    pool: &PgPool,
    id: Uuid,
    verification: Uuid,
    stored: bool,
) -> anyhow::Result<bool> {
    Ok(sqlx::query(
        "update registry_package_capture_retries q set
           state=case when $3 then 'captured' else 'retry_due' end,
           last_outcome=case when $3 then 'captured' else 'storage_fault' end,
           due_at=clock_timestamp()+make_interval(secs=>$4),updated_at=clock_timestamp()
         where id=$1 and verification_id=$2 and state='materializing'
           and (not $3 or exists(select 1 from registry_package_current_pending p
             where p.verification_id=q.verification_id and p.store_id=q.store_id
               and p.source_policy_sha256=q.policy_sha256 and p.source_review_sha256=q.review_sha256
               and p.build_profile_sha256=q.profile_sha256))",
    )
    .bind(id)
    .bind(verification)
    .bind(stored)
    .bind(BACKOFF_SECS as f64)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// Check a scheduler-created job before ordinary verification can begin. The
/// job payload is not an authority: only this exact ledger job ID, input and
/// current operator review can authorize it.
pub async fn authorized_job(
    pool: &PgPool,
    profile: RetryProfile<'_>,
    retry: Uuid,
    job: Uuid,
    input: CandidateInput,
    environment: &str,
    rule: &RegistrySourceRule,
) -> anyhow::Result<bool> {
    profile.validate()?;
    Ok(sqlx::query_scalar(
        "select exists(select 1 from registry_package_current_capture_retries q
         where q.id=$1 and q.retry_job_id=$2 and q.state='recapture_queued'
           and q.candidate_id=$3 and q.input_generation=$4 and q.environment_id=$5
           and q.policy_sha256=$6 and q.store_id=$7 and q.profile_sha256=$8
           and q.review_sha256=$9 and q.signing_key_sha256=$10)",
    )
    .bind(retry)
    .bind(job)
    .bind(input.id)
    .bind(input.generation)
    .bind(environment)
    .bind(&profile.policy.policy_sha256)
    .bind(&profile.policy.store_sha256)
    .bind(profile.profile_sha256)
    .bind(rule.review_sha256()?)
    .bind(crate::sha256_hex(profile.policy.log_key.as_bytes()))
    .fetch_one(pool)
    .await?)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RetryTick {
    pub queued: u32,
    pub recovered: u32,
    pub exhausted: u32,
    pub ineligible: u32,
}

#[derive(sqlx::FromRow)]
struct RetryRow {
    input_generation: i64,
    environment_id: String,
    retries: i32,
    state: String,
    last_outcome: String,
}

async fn mark(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    state: &str,
    outcome: &str,
) -> anyhow::Result<()> {
    sqlx::query("update registry_package_capture_retries set state=$2,last_outcome=$3,retry_job_id=null,updated_at=clock_timestamp() where id=$1")
        .bind(id).bind(state).bind(outcome).execute(&mut **tx).await?;
    Ok(())
}

/// Once per minute, recheck and advance at most four due rows. A deterministic
/// idempotency key and an atomic job+ledger transaction prevent duplicate
/// recaptures even if a response is lost. No ordinary candidate state is edited.
/// A refused row is due once the verifier is another than the one it was refused
/// under, and then gets one recapture, outside the retry budget, per verifier.
pub async fn schedule(pool: &PgPool, profile: RetryProfile<'_>) -> anyhow::Result<RetryTick> {
    profile.validate()?;
    let mut result = RetryTick::default();
    if profile.policy.review_digests.is_empty() {
        return Ok(result);
    }
    let due: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "select q.id,q.candidate_id from registry_package_capture_retries q
         where q.policy_sha256=$1 and q.store_id=$2 and q.profile_sha256=$3 and q.review_sha256=any($4)
           and ((q.state in ('materializing','retry_due','recapture_queued') and q.due_at<=statement_timestamp()
             and (q.state<>'recapture_queued' or exists(select 1 from jobs j where j.id=q.retry_job_id and j.state in ('done','failed'))))
             or (q.state='refused' and q.refused_under is distinct from $6))
         order by q.due_at,q.id limit $5")
        .bind(&profile.policy.policy_sha256).bind(&profile.policy.store_sha256).bind(profile.profile_sha256)
        .bind(&profile.policy.review_digests).bind(MAX_TICK).bind(profile.verifier).fetch_all(pool).await?;
    for (id, candidate) in due {
        let mut tx = pool.begin().await?;
        // Lock in the same order as record::record, then recheck the due row.
        sqlx::query("select id from candidates where id=$1 for update")
            .bind(candidate)
            .fetch_one(&mut *tx)
            .await?;
        let row: Option<RetryRow> = sqlx::query_as(
            "select q.input_generation,q.environment_id,q.retries,q.state,q.last_outcome from registry_package_capture_retries q
             where q.id=$1 and ((q.state in ('materializing','retry_due','recapture_queued') and q.due_at<=clock_timestamp()
               and (q.state<>'recapture_queued' or exists(select 1 from jobs j where j.id=q.retry_job_id and j.state in ('done','failed'))))
               or (q.state='refused' and q.refused_under is distinct from $2))
             for update")
            .bind(id).bind(profile.verifier).fetch_optional(&mut *tx).await?;
        let Some(row) = row else { continue };
        let class: Option<String> = sqlx::query_scalar(
            "select cost_class from registry_package_current_capture_retries where id=$1 and signing_key_sha256=$2",
        )
        .bind(id)
        .bind(crate::sha256_hex(profile.policy.log_key.as_bytes()))
        .fetch_optional(&mut *tx)
        .await?;
        let Some(class) = class else {
            mark(&mut tx, id, "ineligible", "ineligible").await?;
            tx.commit().await?;
            result.ineligible += 1;
            continue;
        };
        let recovered: bool = sqlx::query_scalar(
            "select exists(select 1 from registry_package_current_pending p join registry_package_capture_retries q on q.id=$1
             and p.verification_id=q.verification_id and p.store_id=q.store_id and p.source_policy_sha256=q.policy_sha256
             and p.source_review_sha256=q.review_sha256 and p.build_profile_sha256=q.profile_sha256)")
            .bind(id).fetch_one(&mut *tx).await?;
        if recovered {
            mark(&mut tx, id, "captured", "captured").await?;
            tx.commit().await?;
            result.recovered += 1;
            continue;
        }
        // A refusal under another verifier gets one recapture under this one, whatever the
        // retries a transient fault used.
        let refused = row.state == "refused";
        if !refused && row.retries >= MAX_RETRIES {
            mark(&mut tx, id, "exhausted", "exhausted").await?;
            tx.commit().await?;
            result.exhausted += 1;
            continue;
        }
        let busy: bool = sqlx::query_scalar(
            "select exists(select 1 from jobs where kind='verify' and state in ('queued','running') and payload->>'candidate'=$1)")
            .bind(candidate.to_string()).fetch_one(&mut *tx).await?;
        if busy {
            sqlx::query("update registry_package_capture_retries set due_at=clock_timestamp()+interval '1 minute' where id=$1")
                .bind(id).execute(&mut *tx).await?;
            tx.commit().await?;
            continue;
        }
        let (next, key) = if refused {
            (
                row.retries,
                format!("registry-recapture:{id}:refused:{}", profile.verifier),
            )
        } else {
            (
                row.retries + 1,
                format!("registry-recapture:{id}:{}", row.retries + 1),
            )
        };
        let payload = serde_json::json!({"candidate":candidate,"input_generation":row.input_generation,"environment":row.environment_id,"registry_capture_retry":id});
        let insert = if refused {
            "insert into jobs(kind,payload,priority,idempotency_key,max_attempts,cost_class)
             values('verify',$1,250,$2,1,$3)
             on conflict (idempotency_key) where idempotency_key is not null do nothing returning id"
        } else {
            "insert into jobs(kind,payload,priority,idempotency_key,max_attempts,cost_class)
             values('verify',$1,250,$2,1,$3) returning id"
        };
        let job: Option<Uuid> = sqlx::query_scalar(insert)
            .bind(payload)
            .bind(key)
            .bind(class)
            .fetch_optional(&mut *tx)
            .await?;
        // The one recapture of a refusal under this verifier was already made, and a worker
        // under another verifier refused it since: a rollout. It ends here.
        let Some(job) = job else {
            mark(&mut tx, id, "exhausted", "exhausted").await?;
            tx.commit().await?;
            result.exhausted += 1;
            continue;
        };
        let previous = if row.state == "materializing" {
            "interrupted"
        } else if row.state == "recapture_queued" {
            "recapture_failed"
        } else {
            row.last_outcome.as_str()
        };
        sqlx::query("update registry_package_capture_retries set state='recapture_queued',last_outcome=$2,retry_job_id=$3,retries=$4,due_at=clock_timestamp()+interval '5 minutes',updated_at=clock_timestamp() where id=$1")
            .bind(id).bind(previous).bind(job).bind(next).execute(&mut *tx).await?;
        tx.commit().await?;
        result.queued += 1;
    }
    Ok(result)
}
