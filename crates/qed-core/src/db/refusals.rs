//! The runs that QED's own policy refused from their inputs alone (`crate::refusal`), as the worker
//! records them in `input_refusals` (`migrations/0440_input_refusals.sql`), and how the job of a
//! recorded run ends.
//!
//! A refusal is a fault: no verdict, and the candidate shows the fault with its reason. Its row
//! names the inputs, the policy that refused and the verifier the worker ran. Until one of those
//! changes, the job's retries and the fault sweep leave the inputs alone
//! (`qed_worker::sweep::retry_faults_under`).

use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::attestation::Attestation;
use crate::db::jobs;
use crate::db::registry::CandidateInput;
use crate::run::RunResult;

/// Record that `verification`, a run of `input`, was refused by `policy` under `verifier`. The
/// same inputs refused again under the same policy and verifier add nothing.
pub async fn record(
    tx: &mut Transaction<'_, Postgres>,
    input: CandidateInput,
    verification: Uuid,
    policy: &str,
    verifier: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "insert into input_refusals (candidate_id, input_generation, policy, verifier, verification_id)
         values ($1, $2, $3, $4, $5)
         on conflict (candidate_id, input_generation, policy, verifier) do nothing",
    )
    .bind(input.id)
    .bind(input.generation)
    .bind(policy)
    .bind(verifier)
    .bind(verification)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// End the job of the run `att`, recorded as `verification` in `tx`, the transaction that recorded
/// it. A pass or a fail completes it. A refusal ends it too, whatever attempts are left, and is
/// recorded under `verifier`. Any other fault queues it again after a backoff while attempts
/// remain ([`jobs::retry_fault`]). Returns false, having recorded nothing, when `worker` lost the
/// job's lease; the caller then rolls back.
pub async fn finish_job(
    tx: &mut Transaction<'_, Postgres>,
    job: Uuid,
    worker: &str,
    input: CandidateInput,
    verification: Uuid,
    att: &Attestation,
    verifier: &str,
) -> anyhow::Result<bool> {
    if att.claim.result != RunResult::Fault {
        return jobs::complete(&mut **tx, job, worker).await;
    }
    let Some(policy) = crate::refusal::of_run(&att.steps) else {
        return jobs::retry_fault(&mut **tx, job, worker, &att.claim.reason).await;
    };
    if !jobs::finish_refused(&mut **tx, job, worker, &att.claim.reason).await? {
        return Ok(false);
    }
    record(tx, input, verification, policy, verifier).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::db::jobs::NewJob;
    use crate::db::testdb;
    use crate::refusal::INPUT_POLICY;
    use crate::run::{StepKind, StepRecord, StepVerdict};

    fn step(name: &str, kind: StepKind) -> StepRecord {
        let mut s = crate::attestation::tests::sample().steps[0].clone();
        s.name = name.into();
        s.kind = kind;
        s
    }

    /// A run whose steps are `steps`, its result and reason following from them.
    fn run(steps: Vec<StepRecord>) -> Attestation {
        let mut a = crate::attestation::tests::sample();
        a.claim.result = RunResult::of_steps(&steps);
        a.claim.reason = steps
            .iter()
            .find(|s| s.counts && s.verdict == StepVerdict::Fault)
            .map(|s| s.reason.clone())
            .unwrap_or_default();
        a.steps = steps;
        a
    }

    /// A job of `candidate` with three attempts, claimed by worker `w`.
    async fn claimed(pool: &sqlx::PgPool, candidate: Uuid) -> Uuid {
        let mut j = NewJob::new("verify", json!({"candidate": candidate.to_string()}));
        j.max_attempts = 3;
        let id = jobs::enqueue(pool, j).await.unwrap();
        let kinds = ["verify".to_string()];
        let classes = ["M".to_string()];
        let claimed = jobs::claim(pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, id);
        id
    }

    async fn job(pool: &sqlx::PgPool, id: Uuid) -> (String, i32, Option<String>) {
        sqlx::query_as("select state, attempts, last_error from jobs where id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn refusals(pool: &sqlx::PgPool, candidate: Uuid) -> Vec<(i64, String, String, Uuid)> {
        sqlx::query_as(
            "select input_generation, policy, verifier, verification_id from input_refusals
             where candidate_id = $1 order by recorded_at",
        )
        .bind(candidate)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    /// The dependency scan refused a project that pins ProofWidgets, whose repository holds
    /// `widget/package-lock.json.trace`. That job ends at its first attempt and the refusal is
    /// recorded once. Another worker's lease records nothing, and a fault that is no refusal (a
    /// kernel out of memory) keeps the job's attempts.
    #[tokio::test]
    async fn a_refusal_ends_its_job_and_any_other_fault_is_retried() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        sqlx::query("insert into sources (id, name, kind) values ('t', 'T', 'submissions')")
            .execute(&pool)
            .await
            .unwrap();
        let candidate: Uuid = sqlx::query_scalar(
            "insert into candidates (source_id, external_id, kind, state)
             values ('t', 'proofwidgets-user', 'build', 'running') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let verification: Uuid = sqlx::query_scalar(
            "insert into verifications (verifier_version, started_at, finished_at, result, attestation, attestation_sha256)
             values ('test', now(), now(), 'fault', '{}', repeat('e', 64)) returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let input = CandidateInput::initial(candidate);
        let verifier = "a".repeat(64);
        let mut deps = step("fetch:dependencies", StepKind::Fetch);
        crate::refusal::refuse(
            &mut deps,
            INPUT_POLICY,
            ".lake/packages/proofwidgets/widget/package-lock.json.trace is a Lake build trace; \
             QED builds every module from source"
                .into(),
        );
        let refused = run(vec![step("fetch:source", StepKind::Fetch), deps]);
        assert_eq!(refused.claim.result, RunResult::Fault);

        let id = claimed(&pool, candidate).await;
        let mut tx = pool.begin().await.unwrap();
        assert!(
            !finish_job(
                &mut tx,
                id,
                "other",
                input,
                verification,
                &refused,
                &verifier
            )
            .await
            .unwrap()
        );
        tx.rollback().await.unwrap();
        assert!(refusals(&pool, candidate).await.is_empty());
        let mut tx = pool.begin().await.unwrap();
        assert!(
            finish_job(&mut tx, id, "w", input, verification, &refused, &verifier)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        let (state, attempts, error) = job(&pool, id).await;
        assert_eq!((state.as_str(), attempts), ("done", 1), "two attempts left");
        assert!(error.unwrap().contains("package-lock.json.trace"));
        let want = vec![(0, INPUT_POLICY.to_string(), verifier.clone(), verification)];
        assert_eq!(refusals(&pool, candidate).await, want);
        let mut tx = pool.begin().await.unwrap();
        record(&mut tx, input, verification, INPUT_POLICY, &verifier)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(refusals(&pool, candidate).await, want, "once");

        let mut kernel = step("kernel:lean", StepKind::Kernel);
        kernel.verdict = StepVerdict::Fault;
        kernel.reason = "out of memory: the step used all of the 8192 MiB it may use".into();
        let id = claimed(&pool, candidate).await;
        let mut tx = pool.begin().await.unwrap();
        let oom = run(vec![step("fetch:source", StepKind::Fetch), kernel]);
        assert!(
            finish_job(&mut tx, id, "w", input, verification, &oom, &verifier)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        assert_eq!(job(&pool, id).await.0, "queued", "retried after a backoff");
        assert_eq!(refusals(&pool, candidate).await, want);
    }
}
